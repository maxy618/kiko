use crate::config::{SearchConfig, SearchProviderKind};
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

pub struct WebSearcher {
    client: Client,
    config: SearchConfig,
}

impl WebSearcher {
    pub fn new(config: SearchConfig) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0")
            .build()
            .unwrap_or_default();
        Self { client, config }
    }

    pub async fn search(&self, query: &str, scope: Option<&str>) -> Result<Vec<SearchResult>> {
        match scope.unwrap_or("web").to_lowercase().as_str() {
            "flathub" => self.search_flathub(query).await,
            "archwiki" | "arch" => self.search_archwiki(query).await,
            _ => self.search_web(query).await,
        }
    }

    async fn search_web(&self, query: &str) -> Result<Vec<SearchResult>> {
        match self.config.provider {
            SearchProviderKind::Tavily => {
                if let Some(key) = self.effective_key("TAVILY_API_KEY") {
                    return self.search_tavily(query, &key).await;
                }
                self.search_duckduckgo(query).await
            }
            SearchProviderKind::Brave => {
                if let Some(key) = self.effective_key("BRAVE_API_KEY") {
                    return self.search_brave(query, &key).await;
                }
                self.search_duckduckgo(query).await
            }
            SearchProviderKind::Searxng => {
                if let Some(url) = &self.config.searxng_url {
                    if !url.trim().is_empty() {
                        return self.search_searxng(query, url).await;
                    }
                }
                self.search_duckduckgo(query).await
            }
            SearchProviderKind::Builtin => self.search_duckduckgo(query).await,
        }
    }

    fn effective_key(&self, env_name: &str) -> Option<String> {
        self.config
            .api_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .or_else(|| std::env::var(env_name).ok().filter(|s| !s.trim().is_empty()))
    }

    async fn search_duckduckgo(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!("https://html.duckduckgo.com/html/?q={encoded}");
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .context("DuckDuckGo search request failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("DuckDuckGo returned HTTP {}", resp.status()));
        }
        let body = resp.text().await.context("Failed reading search HTML")?;
        Ok(parse_duckduckgo_html(&body, 6))
    }

    async fn search_flathub(&self, query: &str) -> Result<Vec<SearchResult>> {
        let resp = self
            .client
            .post("https://flathub.org/api/v2/search")
            .json(&serde_json::json!({
                "query": query,
                "hits_per_page": 6
            }))
            .send()
            .await
            .context("Flathub API request failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("Flathub API returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.context("Invalid Flathub JSON")?;
        let mut results = Vec::new();
        if let Some(hits) = json.get("hits").and_then(|h| h.as_array()) {
            for hit in hits.iter().take(6) {
                let app_id = hit.get("app_id").and_then(|v| v.as_str()).unwrap_or("");
                let name = hit.get("name").and_then(|v| v.as_str()).unwrap_or(app_id);
                let summary = hit.get("summary").and_then(|v| v.as_str()).unwrap_or("");
                let verified = hit
                    .get("verification_verified")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if app_id.is_empty() {
                    continue;
                }
                let badge = if verified { " [verified]" } else { "" };
                results.push(SearchResult {
                    title: format!("{name} ({app_id}){badge}"),
                    url: format!("https://flathub.org/apps/{app_id}"),
                    snippet: format!("{summary} | install: flatpak install flathub {app_id}"),
                });
            }
        }
        Ok(results)
    }

    async fn search_archwiki(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!(
            "https://wiki.archlinux.org/api.php?action=opensearch&search={encoded}&limit=6&format=json"
        );
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .context("ArchWiki API request failed")?;
        let json: serde_json::Value = resp.json().await.context("Invalid ArchWiki JSON")?;
        let mut results = Vec::new();
        let titles = json.get(1).and_then(|v| v.as_array());
        let snippets = json.get(2).and_then(|v| v.as_array());
        let urls = json.get(3).and_then(|v| v.as_array());
        if let (Some(titles), Some(urls)) = (titles, urls) {
            for i in 0..titles.len().min(urls.len()).min(6) {
                let title = titles[i].as_str().unwrap_or("").to_string();
                let url = urls[i].as_str().unwrap_or("").to_string();
                let snippet = snippets
                    .and_then(|s| s.get(i))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !title.is_empty() {
                    results.push(SearchResult {
                        title,
                        url,
                        snippet,
                    });
                }
            }
        }
        Ok(results)
    }

    async fn search_tavily(&self, query: &str, api_key: &str) -> Result<Vec<SearchResult>> {
        let resp = self
            .client
            .post("https://api.tavily.com/search")
            .json(&serde_json::json!({
                "api_key": api_key,
                "query": query,
                "max_results": 6,
                "search_depth": "basic"
            }))
            .send()
            .await
            .context("Tavily API request failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("Tavily returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await?;
        let results = json
            .get("results")
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .take(6)
                    .map(|item| SearchResult {
                        title: item
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        url: item
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        snippet: item
                            .get("content")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(results)
    }

    async fn search_brave(&self, query: &str, api_key: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!("https://api.search.brave.com/res/v1/web/search?q={encoded}&count=6");
        let resp = self
            .client
            .get(url)
            .header("X-Subscription-Token", api_key)
            .header("Accept", "application/json")
            .send()
            .await
            .context("Brave Search request failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("Brave Search returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await?;
        let results = json
            .get("web")
            .and_then(|w| w.get("results"))
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .take(6)
                    .map(|item| SearchResult {
                        title: item
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        url: item
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        snippet: item
                            .get("description")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(results)
    }

    async fn search_searxng(&self, query: &str, base_url: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!(
            "{}/search?format=json&q={encoded}",
            base_url.trim_end_matches('/')
        );
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .context("SearXNG search request failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("SearXNG returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await?;
        let results = json
            .get("results")
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .take(6)
                    .map(|item| SearchResult {
                        title: item
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        url: item
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        snippet: item
                            .get("content")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(results)
    }

    pub async fn fetch_url(&self, url: &str) -> Result<String> {
        let resp = self
            .client
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .with_context(|| format!("Failed fetching {url}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("GET {url} returned HTTP {}", resp.status()));
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();
        let body = resp.text().await.context("Failed reading response body")?;
        let text = if content_type.contains("html") || body.contains("<html") {
            extract_clean_text(&body)
        } else {
            collapse_whitespace(&body)
        };
        Ok(truncate_chars(&text, 20000))
    }
}

pub fn format_results_for_llm(results: &[SearchResult]) -> String {
    if results.is_empty() {
        return "No search results found.".to_string();
    }
    results
        .iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "{}. {}\n   URL: {}\n   {}",
                i + 1,
                r.title,
                r.url,
                r.snippet.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn parse_duckduckgo_html(html: &str, max: usize) -> Vec<SearchResult> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut anchor_positions: Vec<(usize, usize, String, String)> = Vec::new();

    // Locate every <a ... class="...result__a..." ... href="...">title</a>
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<a") {
        let tag_start = pos + rel;
        let after_a = tag_start + 2;
        if let Some(next_b) = lower.as_bytes().get(after_a) {
            if !next_b.is_ascii_whitespace() {
                pos = after_a;
                continue;
            }
        } else {
            break;
        }
        let Some(tag_end_rel) = lower[after_a..].find('>') else {
            break;
        };
        let tag_end = after_a + tag_end_rel;
        let attrs_raw = &html[after_a..tag_end];
        let attrs_lower = &lower[after_a..tag_end];

        if let Some(cls) = extract_attr(attrs_raw, attrs_lower, "class") {
            if cls.split_whitespace().any(|c| c == "result__a") {
                let raw_href = extract_attr(attrs_raw, attrs_lower, "href").unwrap_or_default();
                let url = unwrap_ddg_redirect(&decode_html_entities(&raw_href));
                let content_start = tag_end + 1;
                if let Some(close_rel) = lower[content_start..].find("</a>") {
                    let close_start = content_start + close_rel;
                    let title = strip_tags(&html[content_start..close_start]);
                    if !title.is_empty() && !url.is_empty() {
                        anchor_positions.push((tag_start, close_start + 4, title, url));
                    }
                    pos = close_start + 4;
                    continue;
                }
            }
        }
        pos = tag_end + 1;
    }

    for (idx, (_start, after_anchor, title, url)) in anchor_positions.iter().enumerate() {
        if out.len() >= max {
            break;
        }
        let slice_end = anchor_positions
            .get(idx + 1)
            .map(|(next_start, _, _, _)| *next_start)
            .unwrap_or(html.len());
        let region = &html[*after_anchor..slice_end];
        let snippet = find_class_element_text(region, "result__snippet").unwrap_or_default();
        out.push(SearchResult {
            title: title.clone(),
            url: url.clone(),
            snippet,
        });
    }

    out
}

fn find_class_element_text(html: &str, target_class: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find('<') {
        let tag_start = pos + rel;
        let name_start = tag_start + 1;
        if name_start >= html.len() || html.as_bytes()[name_start] == b'/' {
            pos = name_start;
            continue;
        }
        let Some(tag_end_rel) = lower[name_start..].find('>') else {
            break;
        };
        let tag_end = name_start + tag_end_rel;
        let tag_inner = &html[name_start..tag_end];
        let tag_inner_lower = &lower[name_start..tag_end];
        let mut split_idx = tag_inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(tag_inner.len());
        let tag_name = &tag_inner_lower[..split_idx];
        if split_idx < tag_inner.len() {
            let attrs_raw = &tag_inner[split_idx..];
            let attrs_lower = &tag_inner_lower[split_idx..];
            if let Some(cls) = extract_attr(attrs_raw, attrs_lower, "class") {
                if cls.split_whitespace().any(|c| c == target_class) {
                    let close_pat = format!("</{tag_name}>");
                    let content_start = tag_end + 1;
                    let content_end = lower[content_start..]
                        .find(&close_pat)
                        .map(|r| content_start + r)
                        .unwrap_or(html.len());
                    return Some(strip_tags(&html[content_start..content_end]));
                }
            }
        } else {
            split_idx = tag_inner.len();
        }
        let _ = split_idx;
        pos = tag_end + 1;
    }
    None
}

fn extract_attr(attrs_raw: &str, attrs_lower: &str, name: &str) -> Option<String> {
    let bytes = attrs_lower.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0;
    while i + name_bytes.len() <= bytes.len() {
        if let Some(rel) = attrs_lower[i..].find(name) {
            let start = i + rel;
            let before_ok = start == 0
                || bytes[start - 1].is_ascii_whitespace()
                || bytes[start - 1] == b'"'
                || bytes[start - 1] == b'\'';
            let mut j = start + name_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if before_ok && j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= bytes.len() {
                    return None;
                }
                if bytes[j] == b'"' || bytes[j] == b'\'' {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    if let Some(end_rel) = attrs_raw[val_start..].find(quote as char) {
                        return Some(attrs_raw[val_start..val_start + end_rel].to_string());
                    }
                    return None;
                } else {
                    let val_start = j;
                    let mut val_end = val_start;
                    while val_end < bytes.len() && !bytes[val_end].is_ascii_whitespace() {
                        val_end += 1;
                    }
                    return Some(attrs_raw[val_start..val_end].to_string());
                }
            }
            i = start + name_bytes.len();
        } else {
            break;
        }
    }
    None
}

fn unwrap_ddg_redirect(href: &str) -> String {
    if let Some(pos) = href.find("uddg=") {
        let rest = &href[pos + 5..];
        let encoded = rest.split('&').next().unwrap_or(rest);
        if let Ok(decoded) = urlencoding::decode(encoded) {
            return decoded.into_owned();
        }
    }
    if href.starts_with("//") {
        return format!("https:{href}");
    }
    href.to_string()
}

fn extract_clean_text(html: &str) -> String {
    let slice = extract_tag_inner(html, "main")
        .or_else(|| extract_tag_inner(html, "article"))
        .or_else(|| extract_tag_inner(html, "body"))
        .unwrap_or(html);

    let skip_tags = ["script", "style", "noscript", "svg", "nav", "footer", "header"];
    let lower = slice.to_ascii_lowercase();
    let mut out = String::with_capacity(slice.len().min(8192));
    let mut pos = 0;

    while pos < slice.len() {
        if let Some(rel) = slice[pos..].find('<') {
            let lt = pos + rel;
            out.push_str(&slice[pos..lt]);
            out.push(' ');
            if lt + 4 <= slice.len() && &slice[lt..lt + 4] == "<!--" {
                pos = slice[lt + 4..]
                    .find("-->")
                    .map(|r| lt + 4 + r + 3)
                    .unwrap_or(slice.len());
                continue;
            }
            let name_start = lt + 1;
            let Some(gt_rel) = slice[name_start..].find('>') else {
                break;
            };
            let gt = name_start + gt_rel;
            let tag_body = lower[name_start..gt].trim();
            if !tag_body.starts_with('/') {
                let tag_name = tag_body
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("");
                if skip_tags.contains(&tag_name) && !tag_body.ends_with('/') {
                    let close_pat = format!("</{tag_name}");
                    if let Some(close_rel) = lower[gt + 1..].find(&close_pat) {
                        let close_lt = gt + 1 + close_rel;
                        if let Some(close_gt_rel) = slice[close_lt..].find('>') {
                            pos = close_lt + close_gt_rel + 1;
                            continue;
                        }
                    }
                    break;
                }
            }
            pos = gt + 1;
        } else {
            out.push_str(&slice[pos..]);
            break;
        }
    }

    collapse_whitespace(&decode_html_entities(&out))
}

fn extract_tag_inner<'a>(html: &'a str, tag: &str) -> Option<&'a str> {
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&open_pat) {
        let start = pos + rel;
        let after = start + open_pat.len();
        let next = lower.as_bytes().get(after).copied();
        if matches!(next, Some(b'>') | Some(b' ') | Some(b'\n') | Some(b'\t') | Some(b'\r')) {
            let gt = start + lower[start..].find('>')?;
            let inner_start = gt + 1;
            let close_pat = format!("</{tag}");
            if let Some(close_rel) = lower[inner_start..].find(&close_pat) {
                return Some(&html[inner_start..inner_start + close_rel]);
            }
            return Some(&html[inner_start..]);
        }
        pos = after;
    }
    None
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_whitespace(&decode_html_entities(&out))
}

fn decode_html_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        if let Some(semi_rel) = s[i + 1..].find(';').filter(|&r| r <= 10) {
            let ent = &s[i + 1..i + 1 + semi_rel];
            let decoded = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(d) = decoded {
                out.push(d);
                while let Some(&(next_i, _)) = chars.peek() {
                    if next_i <= i + 1 + semi_rel {
                        chars.next();
                    } else {
                        break;
                    }
                }
                continue;
            }
        }
        out.push('&');
    }
    out
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("\n...[truncated]");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ddg_results_and_unwraps_url() {
        let html = r#"
        <html><body>
          <div class="result">
            <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fflathub.org%2Fapps%2Forg.telegram.desktop&rut=abc">Telegram Desktop on Flathub</a>
            <a class="result__snippet">Official desktop client for Telegram.</a>
          </div>
        </body></html>
        "#;
        let res = parse_duckduckgo_html(html, 5);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].title, "Telegram Desktop on Flathub");
        assert_eq!(res[0].url, "https://flathub.org/apps/org.telegram.desktop");
        assert!(res[0].snippet.contains("Official desktop client"));
    }

    #[test]
    fn strips_script_and_style_tags() {
        let html = "<html><body><style>.x{color:red}</style><script>alert(1)</script><main><p>Hello Linux</p></main></body></html>";
        let text = extract_clean_text(html);
        assert_eq!(text, "Hello Linux");
    }
}
