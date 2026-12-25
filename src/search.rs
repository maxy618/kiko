use crate::config::{SearchConfig, SearchProviderKind};
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const KIKO_UA: &str = concat!("kiko-cli/", env!("CARGO_PKG_VERSION"), " (https://github.com/maxy618/kiko)");
const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0";

fn ddg_gate() -> &'static tokio::sync::Mutex<Option<Instant>> {
    static GATE: OnceLock<tokio::sync::Mutex<Option<Instant>>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(None))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Clone)]
pub struct WebSearcher {
    client: Client,
    api_client: Client,
    config: SearchConfig,
}

impl WebSearcher {
    pub fn new(config: SearchConfig) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(BROWSER_UA)
            .build()
            .unwrap_or_default();
        let api_client = Client::builder()
            .timeout(Duration::from_secs(8))
            .user_agent(KIKO_UA)
            .build()
            .unwrap_or_default();
        Self {
            client,
            api_client,
            config,
        }
    }

    pub fn search_config_clone(&self) -> SearchConfig {
        self.config.clone()
    }

    pub async fn search(&self, query: &str, scope: Option<&str>) -> Result<Vec<SearchResult>> {
        match scope.unwrap_or("web").to_lowercase().as_str() {
            "flathub" => self.search_flathub(query).await,
            "archwiki" | "arch" => self.search_archwiki(query).await,
            "github" | "gh" => self.search_github(query).await,
            "news" => self.search_google_news_rss(query).await,
            "qa" | "so" | "stackexchange" => self.search_qa(query).await,
            "context7" | "libdocs" | "api" => self.search_context7(query).await,
            "packages" | "pkg" | "crates" | "npm" | "pypi" => self.search_packages(query).await,
            "reddit" => self.search_reddit(query).await,
            "docs" | "man" | "tldr" => {
                let (c7, local) = tokio::join!(
                    self.search_context7(query),
                    self.search_local_docs(query),
                );
                let mut out = local.unwrap_or_default();
                if let Ok(docs) = c7 {
                    out.extend(docs);
                }
                Ok(out)
            }
            "local_docs" => self.search_local_docs(query).await,
            _ => self.search_web(query).await,
        }
    }

    /// Deep single-call recursive search: intent-routed multi-engine discovery +
    /// automatic top-page extraction + one follow-up refinement when coverage is thin.
    pub async fn search_recursive(&self, query: &str, scope: Option<&str>) -> Result<(String, String, usize)> {
        let sc = scope.unwrap_or("web").to_lowercase();
        let hits = if sc != "web" {
            self.search(query, Some(&sc)).await?
        } else {
            self.search_intent_fanout(query).await
        };
        let mut ranked = crate::research::rank_search_results(query, hits);
        let avg_snip: usize = if ranked.is_empty() {
            0
        } else {
            ranked.iter().take(4).map(|r| r.snippet.chars().count()).sum::<usize>() / ranked.len().min(4)
        };

        // Round 2: concurrently fetch top 3 HTTP pages when snippets are thin or general web scope.
        let mut passages = Vec::new();
        let should_fetch = !ranked.is_empty() && (sc == "web" || avg_snip < 140 || ranked.len() < 3);
        if should_fetch {
            let mut to_fetch = Vec::new();
            for r in &ranked {
                if to_fetch.len() >= 3 {
                    break;
                }
                if r.url.starts_with("http") && !r.url.contains("news.google.com/rss") {
                    to_fetch.push(r.clone());
                }
            }
            let handles: Vec<_> = to_fetch
                .into_iter()
                .map(|r| {
                    let s = self.clone();
                    tokio::spawn(async move {
                        let res = tokio::time::timeout(Duration::from_secs(6), s.fetch_url(&r.url)).await;
                        (r, res)
                    })
                })
                .collect();
            for h in handles {
                if let Ok((r, Ok(Ok(text)))) = h.await {
                    let mined = crate::research::extract_top_passages(query, &r.url, &r.title, &text, 2);
                    passages.extend(mined);
                }
            }
        }

        // Round 2b: automatic single follow-up query when coverage is still thin (web scope only).
        if sc == "web" && (ranked.len() < 3 || (passages.is_empty() && avg_snip < 90)) {
            let refined = compact_search_keywords(query, 5);
            if !refined.is_empty() && !refined.eq_ignore_ascii_case(query.trim()) {
                let (w2, c2, g2) = tokio::join!(
                    self.search_duckduckgo_lite(&refined),
                    self.search_context7(&refined),
                    self.search_github(&refined),
                );
                for res in [w2, c2, g2] {
                    if let Ok(more) = res {
                        ranked.extend(more);
                    }
                }
                ranked = crate::research::rank_search_results(query, ranked);
            }
        }

        let top_hits: Vec<SearchResult> = ranked.into_iter().take(8).collect();
        let count = top_hits.len();
        let mut full = format_results_for_llm(&top_hits);
        if !passages.is_empty() {
            passages.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
            full.push_str("\n\n## Extracted Passages\n");
            for p in passages.iter().take(6) {
                full.push_str(&format!("\n- **{}** ({})\n  {}\n", p.title, p.url, p.text.trim()));
            }
        }
        let compact = truncate_chars(&full, 3600);
        Ok((compact, full, count))
    }

    async fn search_intent_fanout(&self, query: &str) -> Vec<SearchResult> {
        let lower = query.to_lowercase();
        let is_code = [
            "api", "sdk", "crate", "rust", "python", "typescript", "javascript", "react", "vue",
            "nextjs", "three.js", "threejs", "vite", "cargo", "npm", "pip", "openpyxl", "docx",
            "pptx", "error", "exception", "compile", "borrow", "async", "tokio", "css", "html",
            "sql", "regex", "json", "library", "docs", "function", "import",
        ]
        .iter()
        .any(|k| lower.contains(k));
        let is_linux = [
            "linux", "fedora", "arch", "ubuntu", "debian", "systemd", "flatpak", "dnf", "pacman",
            "apt", "pipewire", "wayland", "gnome", "kde", "hyprland", "kernel", "nvidia", "amdgpu",
            "grub", "btrfs", "wifi", "bluetooth", "audio", "driver", "линукс", "федора", "арч",
        ]
        .iter()
        .any(|k| lower.contains(k));
        let is_news = [
            "news", "today", "latest", "release", "2025", "2026", "новост", "сегодня", "релиз",
        ]
        .iter()
        .any(|k| lower.contains(k));

        let mut collected = Vec::new();
        if is_code {
            let (web, c7, gh, so) = tokio::join!(
                self.search_web(query),
                self.search_context7(query),
                self.search_github(query),
                self.search_stackexchange(query, "stackoverflow"),
            );
            for r in [web, c7, gh, so] {
                if let Ok(items) = r {
                    collected.extend(items);
                }
            }
        } else if is_linux {
            let (web, aw, ux, rd) = tokio::join!(
                self.search_web(query),
                self.search_archwiki(query),
                self.search_stackexchange(query, "unix"),
                self.search_reddit(query),
            );
            for r in [web, aw, ux, rd] {
                if let Ok(items) = r {
                    collected.extend(items);
                }
            }
        } else if is_news {
            let (web, news, wiki) = tokio::join!(
                self.search_web(query),
                self.search_google_news_rss(query),
                self.search_wikipedia(query),
            );
            for r in [web, news, wiki] {
                if let Ok(items) = r {
                    collected.extend(items);
                }
            }
        } else {
            let (web, wiki, rd, hn) = tokio::join!(
                self.search_web(query),
                self.search_wikipedia(query),
                self.search_reddit(query),
                self.search_hn_algolia(query),
            );
            for r in [web, wiki, rd, hn] {
                if let Ok(items) = r {
                    collected.extend(items);
                }
            }
        }
        collected
    }

    /// Context7 REST API (`/api/v3/search`) for live framework/library documentation and code snippets.
    async fn search_context7(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!("https://context7.com/api/v3/search?query={encoded}&type=json");
        let mut req = self.api_client.get(&url);
        if let Some(key) = self
            .config
            .context7_api_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| std::env::var("CONTEXT7_API_KEY").ok().filter(|s| !s.trim().is_empty()))
        {
            req = req.bearer_auth(key.trim());
        }
        let resp = req.send().await.context("Context7 request failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("Context7 HTTP {}", resp.status()));
        }
        let body = resp.text().await?;
        Ok(parse_context7_response(&body))
    }

    /// DuckDuckGo Lite HTML endpoint fallback when `html.duckduckgo.com` throttles with HTTP 202.
    async fn search_duckduckgo_lite(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!("https://lite.duckduckgo.com/lite/?q={encoded}");
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .context("DDG Lite request failed")?;
        if resp.status().as_u16() != 200 {
            return Err(anyhow!("DDG Lite HTTP {}", resp.status()));
        }
        let html = resp.text().await?;
        let hits = parse_ddg_lite_html(&html, 6);
        if hits.is_empty() {
            return Err(anyhow!("DDG Lite returned no hits"));
        }
        Ok(hits)
    }

    async fn search_reddit(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!("https://old.reddit.com/search.json?q={encoded}&limit=5&sort=relevance");
        let resp = self
            .api_client
            .get(&url)
            .send()
            .await
            .context("Reddit search failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("Reddit HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(children) = json.pointer("/data/children").and_then(|v| v.as_array()) {
            for c in children.iter().take(5) {
                let Some(d) = c.get("data") else { continue };
                let title = d.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let permalink = d.get("permalink").and_then(|v| v.as_str()).unwrap_or("");
                let sub = d.get("subreddit_name_prefixed").and_then(|v| v.as_str()).unwrap_or("");
                let score = d.get("score").and_then(|v| v.as_i64()).unwrap_or(0);
                let selftext = d.get("selftext").and_then(|v| v.as_str()).unwrap_or("");
                if !title.is_empty() && !permalink.is_empty() {
                    let snip = if !selftext.trim().is_empty() {
                        truncate_chars(selftext.trim(), 220)
                    } else {
                        format!("{sub} · {score} pts")
                    };
                    out.push(SearchResult {
                        title: format!("[{sub}] {title}"),
                        url: format!("https://www.reddit.com{permalink}"),
                        snippet: snip,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Searches crates.io, npm, PyPI, and Flathub in parallel.
    async fn search_packages(&self, query: &str) -> Result<Vec<SearchResult>> {
        let enc = urlencoding::encode(query);
        let crates_u = format!("https://crates.io/api/v1/crates?q={enc}&per_page=3");
        let npm_u = format!("https://registry.npmjs.org/-/v1/search?text={enc}&size=3");
        let pypi_name: String = query
            .split_whitespace()
            .next()
            .unwrap_or("")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        let (cr, np, py, fh) = tokio::join!(
            self.api_client.get(crates_u).send(),
            self.api_client.get(npm_u).send(),
            async {
                if pypi_name.is_empty() {
                    return None;
                }
                self.api_client
                    .get(format!("https://pypi.org/pypi/{pypi_name}/json"))
                    .send()
                    .await
                    .ok()
            },
            self.search_flathub(query),
        );
        let mut out = Vec::new();
        if let Ok(r) = cr {
            if let Ok(j) = r.json::<serde_json::Value>().await {
                if let Some(arr) = j.get("crates").and_then(|v| v.as_array()) {
                    for item in arr.iter().take(3) {
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let ver = item.get("max_version").and_then(|v| v.as_str()).unwrap_or("");
                        let desc = item.get("description").and_then(|v| v.as_str()).unwrap_or("");
                        if !name.is_empty() {
                            out.push(SearchResult {
                                title: format!("crate {name} {ver}"),
                                url: format!("https://crates.io/crates/{name}"),
                                snippet: truncate_chars(desc, 180),
                            });
                        }
                    }
                }
            }
        }
        if let Ok(r) = np {
            if let Ok(j) = r.json::<serde_json::Value>().await {
                if let Some(arr) = j.get("objects").and_then(|v| v.as_array()) {
                    for item in arr.iter().take(3) {
                        if let Some(pkg) = item.get("package") {
                            let name = pkg.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let ver = pkg.get("version").and_then(|v| v.as_str()).unwrap_or("");
                            let desc = pkg.get("description").and_then(|v| v.as_str()).unwrap_or("");
                            if !name.is_empty() {
                                out.push(SearchResult {
                                    title: format!("npm {name}@{ver}"),
                                    url: format!("https://www.npmjs.com/package/{name}"),
                                    snippet: truncate_chars(desc, 180),
                                });
                            }
                        }
                    }
                }
            }
        }
        if let Some(r) = py {
            if r.status().is_success() {
                if let Ok(j) = r.json::<serde_json::Value>().await {
                    if let Some(info) = j.get("info") {
                        let name = info.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let ver = info.get("version").and_then(|v| v.as_str()).unwrap_or("");
                        let sum = info.get("summary").and_then(|v| v.as_str()).unwrap_or("");
                        if !name.is_empty() {
                            out.push(SearchResult {
                                title: format!("pypi {name} {ver}"),
                                url: format!("https://pypi.org/project/{name}/"),
                                snippet: truncate_chars(sum, 180),
                            });
                        }
                    }
                }
            }
        }
        if let Ok(fh_hits) = fh {
            out.extend(fh_hits.into_iter().take(2));
        }
        Ok(out)
    }

    async fn search_github(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!("https://api.github.com/search/repositories?q={encoded}&per_page=5&sort=stars");
        let resp = self
            .api_client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await;
        if let Ok(r) = resp {
            if r.status().is_success() {
                if let Ok(json) = r.json::<serde_json::Value>().await {
                    let mut out = Vec::new();
                    if let Some(items) = json.get("items").and_then(|v| v.as_array()) {
                        for item in items.iter().take(5) {
                            let full_name = item.get("full_name").and_then(|v| v.as_str()).unwrap_or("");
                            let html_url = item.get("html_url").and_then(|v| v.as_str()).unwrap_or("");
                            let desc = item.get("description").and_then(|v| v.as_str()).unwrap_or("");
                            let stars = item.get("stargazers_count").and_then(|v| v.as_u64()).unwrap_or(0);
                            if !full_name.is_empty() && !html_url.is_empty() {
                                out.push(SearchResult {
                                    title: format!("{full_name} (★{stars})"),
                                    url: html_url.to_string(),
                                    snippet: desc.to_string(),
                                });
                            }
                        }
                    }
                    if !out.is_empty() {
                        return Ok(out);
                    }
                }
            }
        }
        self.search_duckduckgo(&format!("site:github.com {query}")).await
    }

    async fn search_local_docs(&self, query: &str) -> Result<Vec<SearchResult>> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|w| {
                w.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    .collect::<String>()
            })
            .filter(|w| !w.is_empty())
            .collect();
        let Some(topic) = tokens.first().cloned() else {
            return Ok(Vec::new());
        };
        let filter_terms: Vec<String> = tokens[1..].iter().map(|s| s.to_lowercase()).collect();
        let mut results = Vec::new();

        if let Ok(Ok(out)) = tokio::time::timeout(
            Duration::from_secs(4),
            tokio::process::Command::new("tldr")
                .arg(&topic)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !text.is_empty() {
                    results.push(SearchResult {
                        title: format!("tldr {topic}"),
                        url: format!("local://tldr/{topic}"),
                        snippet: truncate_chars(&text, 2000),
                    });
                }
            }
        }

        if let Ok(Ok(out)) = tokio::time::timeout(
            Duration::from_secs(4),
            tokio::process::Command::new("man")
                .args(["-P", "cat", &topic])
                .env("MANWIDTH", "100")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !text.is_empty() {
                    let excerpt = if filter_terms.is_empty() {
                        truncate_chars(&text, 2500)
                    } else {
                        extract_matching_lines(&text, &filter_terms, 2500)
                    };
                    results.push(SearchResult {
                        title: format!("man {topic}"),
                        url: format!("local://man/{topic}"),
                        snippet: excerpt,
                    });
                }
            }
        }

        if results.is_empty() {
            if let Ok(out) = tokio::process::Command::new("whatis")
                .arg(&topic)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .await
            {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !text.is_empty() {
                        results.push(SearchResult {
                            title: format!("whatis {topic}"),
                            url: format!("local://whatis/{topic}"),
                            snippet: text,
                        });
                    }
                }
            }
        }

        Ok(results)
    }

    async fn search_web(&self, query: &str) -> Result<Vec<SearchResult>> {
        match self.config.provider {
            SearchProviderKind::Tavily => {
                if let Some(key) = self.effective_key("TAVILY_API_KEY") {
                    if let Ok(hits) = self.search_tavily(query, &key).await {
                        if !hits.is_empty() {
                            return Ok(hits);
                        }
                    }
                }
                self.search_builtin_web(query).await
            }
            SearchProviderKind::Brave => {
                if let Some(key) = self.effective_key("BRAVE_API_KEY") {
                    if let Ok(hits) = self.search_brave(query, &key).await {
                        if !hits.is_empty() {
                            return Ok(hits);
                        }
                    }
                }
                self.search_builtin_web(query).await
            }
            SearchProviderKind::Searxng => {
                if let Some(url) = &self.config.searxng_url {
                    if !url.trim().is_empty() {
                        if let Ok(hits) = self.search_searxng(query, url).await {
                            if !hits.is_empty() {
                                return Ok(hits);
                            }
                        }
                    }
                }
                self.search_builtin_web(query).await
            }
            SearchProviderKind::Builtin => self.search_builtin_web(query).await,
        }
    }

    /// Resilient zero-key search waterfall: DDG HTML -> DDG Lite -> parallel API fan-out
    /// (StackExchange, Context7, Reddit, HN Algolia, Wikipedia, Google News RSS, DDG Instant).
    async fn search_builtin_web(&self, query: &str) -> Result<Vec<SearchResult>> {
        let mut collected: Vec<SearchResult> = Vec::new();
        if let Ok(ddg) = self.search_duckduckgo(query).await {
            if ddg.len() >= 2 {
                return Ok(crate::research::rank_search_results(query, ddg)
                    .into_iter()
                    .take(6)
                    .collect());
            }
            collected.extend(ddg);
        }
        if let Ok(lite) = self.search_duckduckgo_lite(query).await {
            if lite.len() >= 2 {
                collected.extend(lite);
                return Ok(crate::research::rank_search_results(query, collected)
                    .into_iter()
                    .take(6)
                    .collect());
            }
            collected.extend(lite);
        }

        let (se, hn, wiki, news, ia, rd) = tokio::join!(
            self.search_stackexchange(query, "unix"),
            self.search_hn_algolia(query),
            self.search_wikipedia(query),
            self.search_google_news_rss(query),
            self.search_ddg_instant(query),
            self.search_reddit(query),
        );
        for res in [se, hn, wiki, news, ia, rd] {
            if let Ok(items) = res {
                collected.extend(items);
            }
        }

        let mut ranked = crate::research::rank_search_results(query, collected);
        if ranked.len() < 3 {
            let short = compact_search_keywords(query, 5);
            if !short.is_empty() && !short.eq_ignore_ascii_case(query.trim()) {
                let (se2, hn2, aw2, gh2, c7) = tokio::join!(
                    self.search_stackexchange(&short, "stackoverflow"),
                    self.search_hn_algolia(&short),
                    self.search_archwiki(&short),
                    self.search_github(&short),
                    self.search_context7(&short),
                );
                let mut extra = ranked;
                for res in [se2, hn2, aw2, gh2, c7] {
                    if let Ok(items) = res {
                        extra.extend(items);
                    }
                }
                ranked = crate::research::rank_search_results(query, extra);
            }
        }
        Ok(ranked.into_iter().take(6).collect())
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
        // Space DDG requests >= 550 ms apart to avoid burst HTTP 202 throttling.
        {
            let mut last = ddg_gate().lock().await;
            if let Some(prev) = *last {
                let min_gap = Duration::from_millis(550);
                let elapsed = prev.elapsed();
                if elapsed < min_gap {
                    tokio::time::sleep(min_gap - elapsed).await;
                }
            }
            *last = Some(Instant::now());
        }

        let encoded = urlencoding::encode(query);
        let url = format!("https://html.duckduckgo.com/html/?q={encoded}");
        let resp = self
            .api_client
            .get(url)
            .send()
            .await
            .context("DuckDuckGo search request failed")?;
        let status = resp.status();
        if status.as_u16() != 200 {
            return Err(anyhow!("DuckDuckGo throttled (HTTP {status})"));
        }
        let body = resp.text().await.context("Failed reading search HTML")?;
        let hits = parse_duckduckgo_html(&body, 6);
        if hits.is_empty() {
            return Err(anyhow!("DuckDuckGo returned empty results page"));
        }
        Ok(hits)
    }

    async fn search_qa(&self, query: &str) -> Result<Vec<SearchResult>> {
        let (unix, so) = tokio::join!(
            self.search_stackexchange(query, "unix"),
            self.search_stackexchange(query, "stackoverflow"),
        );
        let mut combined = Vec::new();
        if let Ok(u) = unix {
            combined.extend(u);
        }
        if let Ok(s) = so {
            combined.extend(s);
        }
        Ok(crate::research::rank_search_results(query, combined)
            .into_iter()
            .take(6)
            .collect())
    }

    async fn search_stackexchange(&self, query: &str, site: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!(
            "https://api.stackexchange.com/2.3/search/excerpts?order=desc&sort=relevance&pagesize=6&site={site}&q={encoded}"
        );
        let resp = self
            .api_client
            .get(url)
            .send()
            .await
            .context("StackExchange API failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("StackExchange returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.context("Invalid StackExchange JSON")?;
        Ok(parse_stackexchange_json(&json, site))
    }

    async fn search_wikipedia(&self, query: &str) -> Result<Vec<SearchResult>> {
        let has_cyrillic = query.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
        let host = if has_cyrillic {
            "ru.wikipedia.org"
        } else {
            "en.wikipedia.org"
        };
        let encoded = urlencoding::encode(query);
        let url = format!(
            "https://{host}/w/api.php?action=query&list=search&srlimit=5&format=json&srsearch={encoded}"
        );
        let resp = self
            .api_client
            .get(url)
            .send()
            .await
            .context("Wikipedia API failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("Wikipedia returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.context("Invalid Wikipedia JSON")?;
        Ok(parse_mediawiki_search_json(&json, &format!("https://{host}/wiki/")))
    }

    async fn search_hn_algolia(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!(
            "https://hn.algolia.com/api/v1/search?query={encoded}&hitsPerPage=6"
        );
        let resp = self
            .api_client
            .get(url)
            .send()
            .await
            .context("HN Algolia API failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("HN Algolia returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.context("Invalid HN JSON")?;
        Ok(parse_hn_algolia_json(&json))
    }

    async fn search_google_news_rss(&self, query: &str) -> Result<Vec<SearchResult>> {
        let has_cyrillic = query.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
        let encoded = urlencoding::encode(query);
        let url = if has_cyrillic {
            format!("https://news.google.com/rss/search?q={encoded}&hl=ru&gl=RU&ceid=RU:ru")
        } else {
            format!("https://news.google.com/rss/search?q={encoded}&hl=en-US&gl=US&ceid=US:en")
        };
        let resp = self
            .api_client
            .get(url)
            .send()
            .await
            .context("Google News RSS failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("Google News RSS returned HTTP {}", resp.status()));
        }
        let xml = resp.text().await.context("Failed reading RSS XML")?;
        Ok(parse_rss_items(&xml, 6))
    }

    async fn search_ddg_instant(&self, query: &str) -> Result<Vec<SearchResult>> {
        let encoded = urlencoding::encode(query);
        let url = format!(
            "https://api.duckduckgo.com/?q={encoded}&format=json&no_html=1&skip_disambig=1"
        );
        let resp = self
            .api_client
            .get(url)
            .send()
            .await
            .context("DDG Instant Answer failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("DDG Instant returned HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.context("Invalid DDG Instant JSON")?;
        let mut out = Vec::new();
        let abs = json.get("AbstractText").and_then(|v| v.as_str()).unwrap_or("").trim();
        let abs_url = json.get("AbstractURL").and_then(|v| v.as_str()).unwrap_or("").trim();
        let heading = json.get("Heading").and_then(|v| v.as_str()).unwrap_or(query).trim();
        if !abs.is_empty() && !abs_url.is_empty() {
            out.push(SearchResult {
                title: heading.to_string(),
                url: abs_url.to_string(),
                snippet: abs.to_string(),
            });
        }
        if let Some(topics) = json.get("RelatedTopics").and_then(|v| v.as_array()) {
            for t in topics.iter().take(4) {
                let text = t.get("Text").and_then(|v| v.as_str()).unwrap_or("").trim();
                let link = t.get("FirstURL").and_then(|v| v.as_str()).unwrap_or("").trim();
                if !text.is_empty() && !link.is_empty() {
                    let title = text.split(" - ").next().unwrap_or(text).to_string();
                    out.push(SearchResult {
                        title,
                        url: link.to_string(),
                        snippet: text.to_string(),
                    });
                }
            }
        }
        Ok(out)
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
        // Prefer full-text MediaWiki search (handles multi-word queries far better than prefix opensearch)
        let ft_url = format!(
            "https://wiki.archlinux.org/api.php?action=query&list=search&srlimit=6&format=json&srsearch={encoded}"
        );
        if let Ok(resp) = self.api_client.get(ft_url).send().await {
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    let hits = parse_mediawiki_search_json(&json, "https://wiki.archlinux.org/title/");
                    if !hits.is_empty() {
                        return Ok(hits);
                    }
                }
            }
        }

        // Fallback to opensearch
        let url = format!(
            "https://wiki.archlinux.org/api.php?action=opensearch&search={encoded}&limit=6&format=json"
        );
        let resp = self
            .api_client
            .get(url)
            .send()
            .await
            .context("ArchWiki API request failed")?;
        if !resp.status().is_success() {
            return Err(anyhow!("ArchWiki HTTP {}", resp.status().as_u16()));
        }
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
                "search_depth": "advanced",
                "include_answer": true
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
            .api_client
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
            .api_client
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
        let (text, _) = self.fetch_page_with_links(url).await?;
        Ok(text)
    }

    /// Fetches readable text and outgoing HTTP links `(url, anchor_text)` for recursive research.
    pub async fn fetch_page_with_links(&self, url: &str) -> Result<(String, Vec<(String, String)>)> {
        let resp = self
            .api_client
            .get(url)
            .timeout(Duration::from_secs(8))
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
        if content_type.starts_with("image/")
            || content_type.starts_with("video/")
            || content_type.starts_with("audio/")
            || content_type.contains("pdf")
            || content_type.contains("octet-stream")
            || content_type.contains("zip")
        {
            return Err(anyhow!("Skipped binary content-type: {content_type}"));
        }
        let mut raw_bytes = Vec::new();
        let mut stream = resp;
        const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
        while let Some(chunk) = stream.chunk().await.context("Failed reading response body")? {
            let take = (MAX_BODY_BYTES - raw_bytes.len()).min(chunk.len());
            raw_bytes.extend_from_slice(&chunk[..take]);
            if raw_bytes.len() >= MAX_BODY_BYTES {
                break;
            }
        }
        let body = String::from_utf8_lossy(&raw_bytes).into_owned();
        let is_html = content_type.contains("html") || body.contains("<html");
        let (text, links) = if is_html {
            (extract_clean_text(&body), extract_http_links(&body, url, 24))
        } else {
            (collapse_whitespace(&body), Vec::new())
        };
        Ok((truncate_chars(&text, 20000), links))
    }
}

fn parse_mediawiki_search_json(json: &serde_json::Value, url_prefix: &str) -> Vec<SearchResult> {
    let mut out = Vec::new();
    if let Some(items) = json
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(|s| s.as_array())
    {
        for item in items.iter().take(6) {
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            if title.is_empty() {
                continue;
            }
            let underscored = title.replace(' ', "_");
            let slug = urlencoding::encode(&underscored);
            let snippet_raw = item.get("snippet").and_then(|v| v.as_str()).unwrap_or("");
            let snippet = strip_tags(snippet_raw);
            out.push(SearchResult {
                title: title.to_string(),
                url: format!("{url_prefix}{slug}"),
                snippet,
            });
        }
    }
    out
}

fn parse_stackexchange_json(json: &serde_json::Value, site: &str) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let base = if site == "stackoverflow" {
        "https://stackoverflow.com/q/"
    } else {
        "https://unix.stackexchange.com/q/"
    };
    if let Some(items) = json.get("items").and_then(|v| v.as_array()) {
        for item in items.iter().take(6) {
            let qid = item.get("question_id").and_then(|v| v.as_u64()).unwrap_or(0);
            let title_raw = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let excerpt_raw = item.get("excerpt").and_then(|v| v.as_str()).unwrap_or("");
            let title = strip_tags(title_raw);
            let snippet = strip_tags(excerpt_raw);
            if qid > 0 && !title.is_empty() {
                out.push(SearchResult {
                    title,
                    url: format!("{base}{qid}"),
                    snippet,
                });
            }
        }
    }
    out
}

fn parse_hn_algolia_json(json: &serde_json::Value) -> Vec<SearchResult> {
    let mut out = Vec::new();
    if let Some(hits) = json.get("hits").and_then(|v| v.as_array()) {
        for h in hits.iter().take(6) {
            let title = h.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            if title.is_empty() {
                continue;
            }
            let obj_id = h.get("objectID").and_then(|v| v.as_str()).unwrap_or("");
            let ext_url = h.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
            let url = if !ext_url.is_empty() {
                ext_url.to_string()
            } else if !obj_id.is_empty() {
                format!("https://news.ycombinator.com/item?id={obj_id}")
            } else {
                continue;
            };
            let pts = h.get("points").and_then(|v| v.as_u64()).unwrap_or(0);
            let cmts = h.get("num_comments").and_then(|v| v.as_u64()).unwrap_or(0);
            let snippet = h
                .get("story_text")
                .and_then(|v| v.as_str())
                .map(|s| truncate_chars(&strip_tags(s), 240))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("HN discussion ({pts} points, {cmts} comments)"));
            out.push(SearchResult {
                title: title.to_string(),
                url,
                snippet,
            });
        }
    }
    out
}

fn extract_xml_tag(block: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let Some(start) = block.find(&open) else {
        return String::new();
    };
    let after_open = start + open.len();
    let Some(gt_rel) = block[after_open..].find('>') else {
        return String::new();
    };
    let inner_start = after_open + gt_rel + 1;
    let Some(end_rel) = block[inner_start..].find(&close) else {
        return String::new();
    };
    let raw = block[inner_start..inner_start + end_rel].trim();
    let un_cdata = raw
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(raw);
    strip_tags(un_cdata)
}

fn parse_rss_items(xml: &str, max: usize) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while out.len() < max {
        let Some(rel) = xml[pos..].find("<item>") else {
            break;
        };
        let item_start = pos + rel + 6;
        let Some(end_rel) = xml[item_start..].find("</item>") else {
            break;
        };
        let block = &xml[item_start..item_start + end_rel];
        let title = extract_xml_tag(block, "title");
        let link = extract_xml_tag(block, "link");
        let pub_date = extract_xml_tag(block, "pubDate");
        let source = extract_xml_tag(block, "source");
        if !title.is_empty() && link.starts_with("http") {
            let desc = extract_xml_tag(block, "description");
            let mut meta = String::new();
            if !source.is_empty() {
                meta.push_str(&source);
            }
            if !pub_date.is_empty() {
                if !meta.is_empty() {
                    meta.push_str(" · ");
                }
                let short_date: String = pub_date.chars().take(16).collect();
                meta.push_str(short_date.trim());
            }
            let snippet = if !desc.trim().is_empty() && desc.trim() != title.trim() {
                if meta.is_empty() {
                    truncate_chars(&desc, 220)
                } else {
                    format!("{meta} — {}", truncate_chars(&desc, 180))
                }
            } else {
                meta
            };
            out.push(SearchResult {
                title,
                url: link,
                snippet,
            });
        }
        pos = item_start + end_rel + 7;
    }
    out
}

fn extract_http_links(html: &str, base_url: &str, max: usize) -> Vec<(String, String)> {
    let base_origin = base_url
        .split_once("://")
        .map(|(sc, rest)| {
            let host = rest.split('/').next().unwrap_or(rest);
            format!("{sc}://{host}")
        })
        .unwrap_or_default();
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while out.len() < max {
        let Some(rel) = lower[pos..].find("<a") else {
            break;
        };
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
        let Some(gt_rel) = lower[after_a..].find('>') else {
            break;
        };
        let tag_end = after_a + gt_rel;
        let attrs_raw = &html[after_a..tag_end];
        let attrs_lower = &lower[after_a..tag_end];
        let content_start = tag_end + 1;
        if let Some(href_raw) = extract_attr(attrs_raw, attrs_lower, "href") {
            let href_dec = decode_html_entities(&href_raw);
            let resolved = if href_dec.starts_with("http://") || href_dec.starts_with("https://") {
                href_dec
            } else if href_dec.starts_with('/') && !href_dec.starts_with("//") && !base_origin.is_empty() {
                format!("{base_origin}{href_dec}")
            } else {
                String::new()
            };
            if let Some(close_rel) = lower[content_start..].find("</a>") {
                let close_start = content_start + close_rel;
                let anchor = strip_tags(&html[content_start..close_start]);
                if resolved.starts_with("http")
                    && !resolved.contains('#')
                    && !resolved.contains("javascript:")
                    && anchor.chars().count() >= 4
                    && !out.iter().any(|(u, _)| u == &resolved)
                {
                    out.push((resolved, truncate_chars(&anchor, 100)));
                }
                pos = close_start + 4;
                continue;
            }
        }
        pos = content_start;
    }
    out
}

fn compact_search_keywords(query: &str, max_terms: usize) -> String {
    // Keep distro names (fedora, arch, ubuntu, linux) and years (2025, 2026) intact.
    const NOISE: &[&str] = &[
        "the", "and", "for", "with", "how", "what", "why", "best", "top", "good",
        "guide", "tutorial", "list", "review", "please", "can", "you", "find",
    ];
    let kept: Vec<&str> = query
        .split_whitespace()
        .filter(|w| {
            let clean = w.trim_matches(|c: char| !c.is_alphanumeric());
            clean.chars().count() >= 2 && !NOISE.contains(&clean.to_lowercase().as_str())
        })
        .take(max_terms)
        .collect();
    if kept.len() >= 2 {
        kept.join(" ")
    } else {
        query.split_whitespace().take(max_terms).collect::<Vec<_>>().join(" ")
    }
}

fn extract_matching_lines(text: &str, terms: &[String], max_chars: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut picked = Vec::new();
    let mut used = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        let lower = line.to_lowercase();
        if terms.iter().any(|t| lower.contains(t.as_str())) {
            let s = i.saturating_sub(1);
            let e = (i + 3).min(lines.len());
            for j in s..e {
                if !used[j] {
                    used[j] = true;
                    picked.push(lines[j]);
                }
            }
        }
        if picked.len() >= 60 {
            break;
        }
    }
    if picked.is_empty() {
        truncate_chars(text, max_chars)
    } else {
        truncate_chars(&picked.join("\n"), max_chars)
    }
}

pub fn parse_context7_response(body: &str) -> Vec<SearchResult> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) {
        for key in ["codeSnippets", "infoSnippets", "results"] {
            if let Some(arr) = json.get(key).and_then(|v| v.as_array()) {
                for item in arr.iter().take(4) {
                    let title = item
                        .get("codeTitle")
                        .or_else(|| item.get("title"))
                        .or_else(|| item.get("breadcrumb"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("Context7 docs");
                    let url = item
                        .get("codeId")
                        .or_else(|| item.get("url"))
                        .or_else(|| item.get("pageId"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("https://context7.com");
                    let content = item
                        .get("content")
                        .or_else(|| item.get("codeList").and_then(|a| a.get(0)).and_then(|o| o.get("code")))
                        .or_else(|| item.get("codeDescription"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !content.trim().is_empty() {
                        out.push(SearchResult {
                            title: format!("[context7] {title}"),
                            url: if url.starts_with("http") {
                                url.to_string()
                            } else {
                                format!("https://context7.com/{}", url.trim_start_matches('/'))
                            },
                            snippet: truncate_chars(content.trim(), 480),
                        });
                    }
                }
            }
        }
        return out;
    }
    // Plain-text Context7 v3 response fallback
    out.push(SearchResult {
        title: "[context7] docs".to_string(),
        url: "https://context7.com".to_string(),
        snippet: truncate_chars(trimmed, 1600),
    });
    out
}

pub fn parse_ddg_lite_html(html: &str, max: usize) -> Vec<SearchResult> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while out.len() < max {
        let Some(rel) = lower[pos..].find("result-link") else {
            break;
        };
        let marker = pos + rel;
        let a_start = lower[..marker].rfind("<a").unwrap_or(marker);
        let Some(gt_rel) = lower[a_start..].find('>') else {
            break;
        };
        let gt = a_start + gt_rel;
        let attrs_raw = &html[a_start..gt];
        let attrs_low = &lower[a_start..gt];
        let raw_href = extract_attr(attrs_raw, attrs_low, "href").unwrap_or_default();
        let url = unwrap_ddg_redirect(&decode_html_entities(&raw_href));
        let Some(close_rel) = lower[gt + 1..].find("</a>") else {
            break;
        };
        let title = strip_tags(&html[gt + 1..gt + 1 + close_rel]);
        let after_a = gt + 1 + close_rel + 4;
        let snippet_end = lower[after_a..].find("result-link").map(|r| after_a + r).unwrap_or(html.len());
        let region = &html[after_a..snippet_end];
        let snippet = find_class_element_text(region, "result-snippet").unwrap_or_default();
        if !title.is_empty() && url.starts_with("http") {
            out.push(SearchResult { title, url, snippet });
        }
        pos = after_a;
    }
    out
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
        let split_idx = tag_inner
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
        }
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
    let block_tags = ["p", "div", "br", "li", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "pre", "blockquote", "section"];
    let lower = slice.to_ascii_lowercase();
    let mut out = String::with_capacity(slice.len().min(8192));
    let mut pos = 0;
    let mut in_pre = false;

    while pos < slice.len() {
        if let Some(rel) = slice[pos..].find('<') {
            let lt = pos + rel;
            out.push_str(&slice[pos..lt]);
            if slice[lt..].starts_with("<!--") {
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
            let is_close = tag_body.starts_with('/');
            let clean_body = tag_body.trim_start_matches('/');
            let tag_name = clean_body
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if !is_close && skip_tags.contains(&tag_name) && !tag_body.ends_with('/') {
                let close_pat = format!("</{tag_name}");
                if let Some(close_rel) = lower[gt + 1..].find(&close_pat) {
                    let close_lt = gt + 1 + close_rel;
                    if let Some(close_gt_rel) = slice[close_lt..].find('>') {
                        pos = close_lt + close_gt_rel + 1;
                        continue;
                    }
                }
                pos = gt + 1;
                continue;
            }
            if tag_name == "pre" {
                in_pre = !is_close;
                out.push_str("\n```\n");
            } else if tag_name == "li" && !is_close {
                out.push_str("\n- ");
            } else if block_tags.contains(&tag_name) {
                out.push('\n');
            } else if !in_pre {
                out.push(' ');
            }
            pos = gt + 1;
        } else {
            out.push_str(&slice[pos..]);
            break;
        }
    }

    let decoded = decode_html_entities(&out);
    let mut cleaned_lines = Vec::new();
    let mut prev_blank = false;
    for raw in decoded.lines() {
        let collapsed = collapse_whitespace(raw);
        if collapsed.is_empty() {
            if !prev_blank {
                cleaned_lines.push(String::new());
                prev_blank = true;
            }
        } else {
            cleaned_lines.push(collapsed);
            prev_blank = false;
        }
    }
    cleaned_lines.join("\n").trim().to_string()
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

    #[test]
    fn extract_clean_text_and_entities_are_utf8_safe() {
        // Multi-byte UTF-8 immediately after `<` must never panic
        let tricky = "<ЯЖ привет <!-- comment --> мир <script>bad()</script><p>ok &amp; &#x2713; &#65; &invalid; &#99999999;</p>";
        let cleaned = extract_clean_text(tricky);
        assert!(cleaned.contains("ok & ✓ A &invalid;"));
        assert!(!cleaned.contains("bad()"));
        assert!(!cleaned.contains("comment"));

        assert_eq!(decode_html_entities("&lt;b&gt;&quot;hi&quot;&apos;&nbsp;x"), "<b>\"hi\"' x");
        assert_eq!(unwrap_ddg_redirect("//example.com/a"), "https://example.com/a");
        assert_eq!(unwrap_ddg_redirect("https://archlinux.org"), "https://archlinux.org");
    }

    #[test]
    fn parses_multiple_ddg_results_and_respects_max() {
        let html = r#"
          <a class="result__a" href="https://a.example">One &amp; Only</a>
          <a class="result__snippet">First snippet</a>
          <a class="result__a" href="https://b.example">Two</a>
          <a class="result__snippet">Second snippet</a>
          <a class="result__a" href="https://c.example">Three</a>
          <a class="result__snippet">Third snippet</a>
        "#;
        let hits = parse_duckduckgo_html(html, 2);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "One & Only");
        assert_eq!(hits[1].url, "https://b.example");
    }

    #[test]
    fn parses_stackexchange_mediawiki_hn_rss_and_links() {
        let se = serde_json::json!({
            "items": [{
                "question_id": 4242,
                "title": "GNOME &amp; Blur extension",
                "excerpt": "Use <b>blur-my-shell</b> on Fedora."
            }]
        });
        let se_hits = parse_stackexchange_json(&se, "unix");
        assert_eq!(se_hits.len(), 1);
        assert_eq!(se_hits[0].url, "https://unix.stackexchange.com/q/4242");
        assert!(se_hits[0].title.contains("GNOME & Blur"));

        let mw = serde_json::json!({
            "query": { "search": [{ "title": "GNOME Shell", "snippet": "Desktop <span class=\"searchmatch\">shell</span>." }] }
        });
        let mw_hits = parse_mediawiki_search_json(&mw, "https://wiki.archlinux.org/title/");
        assert_eq!(mw_hits.len(), 1);
        assert_eq!(mw_hits[0].url, "https://wiki.archlinux.org/title/GNOME_Shell");

        let hn = serde_json::json!({
            "hits": [{ "objectID": "99", "title": "Fedora 45 notes", "url": "https://fedoraproject.org/45", "points": 120, "num_comments": 45 }]
        });
        let hn_hits = parse_hn_algolia_json(&hn);
        assert_eq!(hn_hits.len(), 1);
        assert!(hn_hits[0].snippet.contains("120 points"));

        let rss = r#"<rss><channel><item><title>Linux Kernel 6.14</title><link>https://kernel.org/614</link><pubDate>Tue, 23 Dec 2026 10:00:00 GMT</pubDate><source url="https://kernel.org">Kernel.org</source></item></channel></rss>"#;
        let rss_hits = parse_rss_items(rss, 5);
        assert_eq!(rss_hits.len(), 1);
        assert_eq!(rss_hits[0].url, "https://kernel.org/614");
        assert!(rss_hits[0].snippet.contains("Kernel.org"));

        let html = r#"<a href="/docs/blur">Blur My Shell Docs</a><a href="https://gnome.org/ext">GNOME Ext</a>"#;
        let links = extract_http_links(html, "https://wiki.archlinux.org/title/GNOME", 10);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].0, "https://wiki.archlinux.org/docs/blur");

        assert_eq!(
            compact_search_keywords("best GNOME shell extensions blur panel 2024 2025", 4),
            "GNOME shell extensions blur"
        );
    }
}
