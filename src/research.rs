use crate::search::{SearchResult, WebSearcher};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const EN_STOPWORDS: &[&str] = &[
    "a", "an", "the", "is", "are", "was", "were", "be", "been", "being", "have", "has", "had",
    "do", "does", "did", "will", "would", "could", "should", "may", "might", "can", "to", "of",
    "in", "for", "on", "with", "at", "by", "from", "as", "into", "about", "like", "through",
    "after", "over", "between", "out", "against", "during", "without", "before", "under", "and",
    "or", "but", "if", "then", "than", "so", "not", "no", "it", "its", "this", "that", "these",
    "those", "you", "your", "me", "my", "we", "our", "they", "their", "what", "which", "who",
    "how", "why", "when", "where", "all", "any", "both", "each", "more", "most", "some", "such",
    "only", "own", "same", "also", "very", "just", "now", "use", "using", "used", "get", "make",
];

const RU_STOPWORDS: &[&str] = &[
    "и", "в", "во", "не", "что", "он", "на", "я", "с", "со", "как", "а", "то", "все", "она",
    "так", "его", "но", "да", "ты", "к", "у", "же", "вы", "за", "бы", "по", "только", "ее",
    "мне", "было", "вот", "от", "меня", "еще", "нет", "о", "из", "ему", "теперь", "когда",
    "даже", "ну", "ли", "если", "уже", "или", "ни", "быть", "был", "него", "до", "вас", "для",
    "мы", "это", "этот", "эта", "эти", "при", "про", "без", "под", "над", "через", "после",
    "где", "кто", "какой", "какие", "можно", "нужно", "надо", "очень", "просто", "здесь", "там",
];

#[derive(Debug, Clone)]
pub struct ScoredPassage {
    pub url: String,
    pub title: String,
    pub text: String,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct DeepResearchReport {
    pub topic: String,
    pub rounds_run: u8,
    pub docs_read: usize,
    pub sources: Vec<SearchResult>,
    pub passages: Vec<ScoredPassage>,
    pub followup_terms: Vec<String>,
    pub full_dossier: String,
    pub stats_pill: String,
}

impl DeepResearchReport {
    pub fn compact_for_llm(&self, max_chars: usize, output_handle: Option<&str>) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Deep research for: {}\nStats: {} rounds · {} docs read · {} sources\n",
            self.topic,
            self.rounds_run,
            self.docs_read,
            self.sources.len()
        ));
        if !self.followup_terms.is_empty() {
            out.push_str(&format!(
                "Expanded entities: {}\n",
                self.followup_terms.join(", ")
            ));
        }
        out.push('\n');

        let mut url_to_idx: HashMap<&str, usize> = HashMap::new();
        for (i, src) in self.sources.iter().enumerate() {
            url_to_idx.entry(src.url.as_str()).or_insert(i + 1);
        }

        if !self.passages.is_empty() {
            out.push_str("## Top Evidence\n");
            let budget = max_chars.saturating_sub(out.len() + 700).max(600);
            let mut used = 0usize;
            for p in self.passages.iter().take(8) {
                let cite = url_to_idx.get(p.url.as_str()).copied().unwrap_or(1);
                let snippet: String = p.text.chars().take(420).collect();
                let block = format!("[{cite}] ({:.2}) {}: {}\n", p.score, p.title, snippet.trim());
                if used + block.chars().count() > budget && used > 0 {
                    break;
                }
                out.push_str(&block);
                used += block.chars().count();
            }
            out.push('\n');
        }

        out.push_str("## Sources\n");
        for (i, s) in self.sources.iter().take(10).enumerate() {
            let line = format!("[{}] {} — {}\n", i + 1, s.title, s.url);
            if out.chars().count() + line.chars().count() > max_chars.saturating_sub(140) {
                break;
            }
            out.push_str(&line);
        }

        if let Some(handle) = output_handle {
            out.push_str(&format!(
                "\n[full dossier in {handle} — use query_output(id=\"{handle}\", query=\"...\") for deeper quotes]"
            ));
        }
        out
    }
}

/// Normalizes a URL for deduplication (strips trailing slash, fragment, lowercase host/scheme).
pub fn normalize_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let mut s = without_frag.to_string();
    while s.ends_with('/') && s.len() > 8 {
        s.pop();
    }
    if let Some((scheme, rest)) = s.split_once("://") {
        let lower_scheme = scheme.to_ascii_lowercase();
        if let Some((host, path)) = rest.split_once('/') {
            let clean_host = host
                .to_ascii_lowercase()
                .trim_start_matches("www.")
                .to_string();
            return format!("{lower_scheme}://{clean_host}/{path}");
        }
        let clean_host = rest
            .to_ascii_lowercase()
            .trim_start_matches("www.")
            .to_string();
        return format!("{lower_scheme}://{clean_host}");
    }
    s.to_ascii_lowercase()
}

pub fn url_domain(url: &str) -> String {
    let after = url
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(url);
    after
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .trim_start_matches("www.")
        .to_string()
}

fn tokenize_semantic(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            let tok = cur.trim_matches(|c: char| c == '-' || c == '_');
            if tok.chars().count() >= 2
                && !EN_STOPWORDS.contains(&tok)
                && !RU_STOPWORDS.contains(&tok)
            {
                out.push(tok.to_string());
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        let tok = cur.trim_matches(|c: char| c == '-' || c == '_');
        if tok.chars().count() >= 2
            && !EN_STOPWORDS.contains(&tok)
            && !RU_STOPWORDS.contains(&tok)
        {
            out.push(tok.to_string());
        }
    }
    out
}

fn char_trigrams(text: &str) -> HashMap<String, usize> {
    let cleaned: Vec<char> = text
        .chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    // Collapse consecutive spaces
    let mut norm = Vec::with_capacity(cleaned.len());
    let mut prev_sp = true;
    for c in cleaned {
        if c == ' ' {
            if !prev_sp {
                norm.push(' ');
                prev_sp = true;
            }
        } else {
            norm.push(c);
            prev_sp = false;
        }
    }
    while norm.last() == Some(&' ') {
        norm.pop();
    }
    let mut map = HashMap::new();
    if norm.len() < 3 {
        if !norm.is_empty() {
            let s: String = norm.into_iter().collect();
            *map.entry(s).or_insert(0) += 1;
        }
        return map;
    }
    for w in norm.windows(3) {
        let g: String = w.iter().collect();
        *map.entry(g).or_insert(0) += 1;
    }
    map
}

pub fn trigram_cosine(a: &str, b: &str) -> f64 {
    let ma = char_trigrams(a);
    let mb = char_trigrams(b);
    if ma.is_empty() || mb.is_empty() {
        return 0.0;
    }
    let (small, big) = if ma.len() <= mb.len() {
        (&ma, &mb)
    } else {
        (&mb, &ma)
    };
    let mut dot = 0.0f64;
    for (k, &v) in small {
        if let Some(&v2) = big.get(k) {
            dot += (v as f64) * (v2 as f64);
        }
    }
    if dot == 0.0 {
        return 0.0;
    }
    let na: f64 = ma.values().map(|&v| (v as f64) * (v as f64)).sum::<f64>().sqrt();
    let nb: f64 = mb.values().map(|&v| (v as f64) * (v as f64)).sum::<f64>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        (dot / (na * nb)).clamp(0.0, 1.0)
    }
}

/// Hybrid Unicode BM25-like + character 3-gram cosine similarity in `[0.0, 1.0]`.
/// Handles English and Cyrillic inflections, stems, typos, and package names without external ML deps.
pub fn semantic_score(query: &str, doc: &str) -> f64 {
    let q_tokens = tokenize_semantic(query);
    let d_tokens = tokenize_semantic(doc);
    if q_tokens.is_empty() || d_tokens.is_empty() {
        return 0.0;
    }

    let mut tf: HashMap<&str, usize> = HashMap::new();
    for t in &d_tokens {
        *tf.entry(t.as_str()).or_insert(0) += 1;
    }

    let q_unique: HashSet<&str> = q_tokens.iter().map(String::as_str).collect();
    let k1 = 1.5f64;
    let b = 0.75f64;
    let avgdl = 45.0f64;
    let dl = d_tokens.len() as f64;
    let mut bm25 = 0.0f64;
    let mut matched = 0usize;

    for qt in &q_unique {
        let freq = tf.get(qt).copied().unwrap_or(0) as f64;
        if freq > 0.0 {
            matched += 1;
            let denom = freq + k1 * (1.0 - b + b * (dl / avgdl));
            bm25 += (freq * (k1 + 1.0)) / denom;
        } else {
            // Prefix/stem soft match for Cyrillic & English morphology (min 4 chars)
            let qlen = qt.chars().count();
            if qlen >= 4 {
                let prefix: String = qt.chars().take(qlen.min(5)).collect();
                if d_tokens.iter().any(|dt| dt.starts_with(&prefix) || (dt.chars().count() >= 4 && qt.starts_with(dt.as_str()))) {
                    matched += 1;
                    bm25 += 0.55;
                }
            }
        }
    }

    let max_bm25 = (q_unique.len() as f64) * (k1 + 1.0) * 0.65;
    let bm25_norm = (bm25 / max_bm25.max(1.0)).clamp(0.0, 1.0);
    let coverage = matched as f64 / q_unique.len() as f64;
    let lexical = (0.65 * bm25_norm + 0.35 * coverage).clamp(0.0, 1.0);

    let ngram = trigram_cosine(query, doc);
    (0.55 * lexical + 0.45 * ngram).clamp(0.0, 1.0)
}

pub fn domain_authority_bonus(url: &str) -> f64 {
    let d = url_domain(url);
    if d.contains("archlinux.org")
        || d.contains("fedoraproject.org")
        || d.contains("kernel.org")
        || d.contains("gnome.org")
        || d.contains("flathub.org")
    {
        0.12
    } else if d.contains("github.com")
        || d.contains("unix.stackexchange.com")
        || d.contains("stackoverflow.com")
        || d.contains("askubuntu.com")
        || d.starts_with("docs.")
        || d.starts_with("wiki.")
        || d.contains(".wiki.")
    {
        0.08
    } else if d.contains("wikipedia.org") || d.contains("freedesktop.org") || d.contains("mozilla.org") {
        0.05
    } else {
        0.0
    }
}

/// Deduplicates search results by normalized URL and sorts by hybrid semantic relevance + authority.
pub fn rank_search_results(query: &str, results: Vec<SearchResult>) -> Vec<SearchResult> {
    let mut seen = HashSet::new();
    let mut scored: Vec<(f64, SearchResult)> = Vec::new();
    for res in results {
        let key = normalize_url(&res.url);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        let doc = format!("{} {}", res.title, res.snippet);
        let score = semantic_score(query, &doc) + domain_authority_bonus(&res.url);
        scored.push((score, res));
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().map(|(_, r)| r).collect()
}

/// Splits a fetched page into overlapping ~550-char chunks, scores each semantically,
/// and returns top non-redundant passages (filters near-duplicates with cosine > 0.80).
pub fn extract_top_passages(
    query: &str,
    url: &str,
    title: &str,
    text: &str,
    max_passages: usize,
) -> Vec<ScoredPassage> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || max_passages == 0 {
        return Vec::new();
    }

    let chunk_size = 550usize;
    let step = 350usize;
    let mut candidates = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let end = (start + chunk_size).min(chars.len());
        let chunk: String = chars[start..end].iter().collect();
        let trimmed = chunk.trim();
        if trimmed.chars().count() >= 40 {
            let sc = semantic_score(query, trimmed) + domain_authority_bonus(url) * 0.5;
            candidates.push(ScoredPassage {
                url: url.to_string(),
                title: title.to_string(),
                text: trimmed.to_string(),
                score: sc,
            });
        }
        if end == chars.len() {
            break;
        }
        start += step;
    }

    candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut picked: Vec<ScoredPassage> = Vec::new();
    for cand in candidates {
        if picked.len() >= max_passages {
            break;
        }
        let is_dup = picked
            .iter()
            .any(|p| trigram_cosine(&p.text, &cand.text) > 0.80);
        if !is_dup {
            picked.push(cand);
        }
    }
    picked
}

/// Extracts 2..=4 high-signal technical/novel terms from top passages not present in the original query.
pub fn extract_followup_terms(query: &str, passages: &[ScoredPassage], max_terms: usize) -> Vec<String> {
    if max_terms == 0 || passages.is_empty() {
        return Vec::new();
    }
    let query_tokens: HashSet<String> = tokenize_semantic(query).into_iter().collect();
    let mut freq: HashMap<String, usize> = HashMap::new();
    let mut tech_bonus: HashSet<String> = HashSet::new();

    for p in passages {
        let mut seen_in_passage = HashSet::new();
        for raw in p.text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
            let clean = raw.trim_matches(|c: char| c == '-' || c == '_');
            let len = clean.chars().count();
            if len < 3 || len > 28 {
                continue;
            }
            let lc = clean.to_lowercase();
            if EN_STOPWORDS.contains(&lc.as_str())
                || RU_STOPWORDS.contains(&lc.as_str())
                || query_tokens.contains(&lc)
                || lc.chars().all(|c| c.is_ascii_digit())
            {
                continue;
            }
            if matches!(
                lc.as_str(),
                "http" | "https" | "www" | "com" | "org" | "net" | "html" | "page" | "view"
                    | "edit" | "read" | "more" | "click" | "menu" | "skip" | "home" | "search"
                    | "content" | "retrieved" | "archived" | "navigation" | "category"
            ) {
                continue;
            }
            if seen_in_passage.insert(lc.clone()) {
                *freq.entry(lc.clone()).or_insert(0) += 1;
            }
            let has_upper = clean.chars().any(|c| c.is_uppercase());
            let has_sep = clean.contains('-') || clean.contains('_');
            let has_digit = clean.chars().any(|c| c.is_ascii_digit());
            if has_upper || has_sep || has_digit {
                tech_bonus.insert(lc);
            }
        }
    }

    let mut ranked: Vec<(usize, String)> = freq
        .into_iter()
        .filter(|(term, count)| *count >= 2 || (tech_bonus.contains(term) && *count >= 1))
        .map(|(term, count)| {
            let score = count * 2 + usize::from(tech_bonus.contains(&term));
            (score, term)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked
        .into_iter()
        .take(max_terms)
        .map(|(_, t)| t)
        .collect()
}

fn dedupe_passages(mut passages: Vec<ScoredPassage>, max_total: usize) -> Vec<ScoredPassage> {
    passages.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<ScoredPassage> = Vec::new();
    for p in passages {
        if out.len() >= max_total {
            break;
        }
        let dup = out.iter().any(|k| trigram_cosine(&k.text, &p.text) > 0.80);
        if !dup {
            out.push(p);
        }
    }
    out
}

fn pick_diverse_urls(candidates: &[SearchResult], visited: &HashSet<String>, limit: usize) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut used_domains = HashSet::new();
    // Pass 1: prefer distinct domains
    for r in candidates {
        if out.len() >= limit {
            break;
        }
        let norm = normalize_url(&r.url);
        if !r.url.starts_with("http") || visited.contains(&norm) {
            continue;
        }
        let dom = url_domain(&r.url);
        if used_domains.insert(dom) {
            out.push(r.clone());
        }
    }
    // Pass 2: fill remaining slots if needed
    if out.len() < limit {
        for r in candidates {
            if out.len() >= limit {
                break;
            }
            let norm = normalize_url(&r.url);
            if !r.url.starts_with("http")
                || visited.contains(&norm)
                || out.iter().any(|x| normalize_url(&x.url) == norm)
            {
                continue;
            }
            out.push(r.clone());
        }
    }
    out
}

fn build_full_dossier(
    topic: &str,
    rounds_run: u8,
    docs_read: usize,
    sources: &[SearchResult],
    passages: &[ScoredPassage],
    followup_terms: &[String],
) -> String {
    let mut url_to_idx: HashMap<&str, usize> = HashMap::new();
    for (i, s) in sources.iter().enumerate() {
        url_to_idx.entry(s.url.as_str()).or_insert(i + 1);
    }

    let mut out = String::new();
    out.push_str(&format!("# Deep Research: {topic}\n"));
    out.push_str(&format!(
        "Rounds: {rounds_run} | Docs read: {docs_read} | Sources: {}\n",
        sources.len()
    ));
    if !followup_terms.is_empty() {
        out.push_str(&format!(
            "Expanded entities: {}\n",
            followup_terms.join(", ")
        ));
    }
    out.push('\n');

    out.push_str("## Ranked Evidence Passages\n");
    for (i, p) in passages.iter().enumerate() {
        let cite_badge = match url_to_idx.get(p.url.as_str()).copied() {
            Some(c) => format!("[{c}] "),
            None => String::new(),
        };
        out.push_str(&format!(
            "\n### {}. {cite_badge}{} (score {:.2})\nURL: {}\n{}\n",
            i + 1,
            p.title,
            p.score,
            p.url,
            p.text.trim()
        ));
    }

    out.push_str("\n## Sources\n");
    for (i, s) in sources.iter().enumerate() {
        out.push_str(&format!(
            "[{}] {} — {}\n    {}\n",
            i + 1,
            s.title,
            s.url,
            s.snippet.trim()
        ));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResearchScope {
    Auto,
    Web,
    Local,
    Both,
}

impl ResearchScope {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "web" => ResearchScope::Web,
            "local" | "code" | "repo" | "system" => ResearchScope::Local,
            "both" | "all" => ResearchScope::Both,
            _ => ResearchScope::Auto,
        }
    }
}

pub fn topic_implies_local(topic: &str) -> bool {
    let l = topic.to_lowercase();
    [
        "repo", "codebase", "project", "src/", "file", "module", "bug", "error in",
        "my system", "my machine", "this device", "logs", "config", "проект", "код",
        "репозитор", "файл", "лог", "на моем", "на моём", "устройств", "систем",
    ]
    .iter()
    .any(|k| l.contains(k))
}

/// Scans the local workspace for files matching `topic` terms (case-insensitive substring match).
pub fn run_local_discovery(topic: &str, cwd: &str) -> Vec<ScoredPassage> {
    let root = std::path::Path::new(cwd);
    if !root.is_dir() {
        return Vec::new();
    }
    let terms: Vec<String> = tokenize_semantic(topic).into_iter().take(6).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut scanned = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 || scanned > 350 || hits.len() >= 10 {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let ft = match ent.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                continue;
            }
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            if ft.is_dir() {
                if !crate::coder_tools::SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            let meta_ok = ft.is_file() && ent.metadata().map(|m| m.len() <= 200_000).unwrap_or(false);
            if !meta_ok {
                continue;
            }
            scanned += 1;
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            let mut match_lines = Vec::new();
            let mut score = 0.0f64;
            for (li, line) in text.lines().enumerate() {
                let ll = line.to_lowercase();
                let mut matched = false;
                for t in &terms {
                    if ll.contains(t.as_str()) {
                        score += 1.0;
                        matched = true;
                    }
                }
                if matched && match_lines.len() < 4 {
                    match_lines.push(format!("{}: {}", li + 1, line.trim().chars().take(140).collect::<String>()));
                }
            }
            if !match_lines.is_empty() {
                let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().to_string();
                hits.push(ScoredPassage {
                    url: format!("file://{}", p.display()),
                    title: format!("local:{rel}"),
                    text: match_lines.join("\n"),
                    score: (score / terms.len() as f64).min(3.0),
                });
            }
        }
    }
    hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(6);
    hits
}

/// Scoped deep research combining multi-round web/Context7/GitHub/QA research with local codebase discovery.
pub async fn run_deep_research_scoped<F>(
    searcher: &WebSearcher,
    topic: &str,
    sub_queries: &[String],
    depth: u8,
    max_sources: usize,
    scope: ResearchScope,
    cwd: Option<&str>,
    mut on_progress: F,
) -> DeepResearchReport
where
    F: FnMut(String),
{
    let use_local = match scope {
        ResearchScope::Local | ResearchScope::Both => cwd.is_some(),
        ResearchScope::Web => false,
        ResearchScope::Auto => cwd.is_some() && topic_implies_local(topic),
    };
    let use_web = !matches!(scope, ResearchScope::Local);

    let local_passages = if use_local {
        on_progress("scanning local workspace".to_string());
        run_local_discovery(topic, cwd.unwrap_or("."))
    } else {
        Vec::new()
    };

    if !use_web {
        let mut sources = Vec::new();
        for p in &local_passages {
            sources.push(SearchResult {
                title: p.title.clone(),
                url: p.url.clone(),
                snippet: p.text.clone(),
            });
        }
        let full_dossier = build_full_dossier(topic, 1, local_passages.len(), &sources, &local_passages, &[]);
        return DeepResearchReport {
            topic: topic.to_string(),
            rounds_run: 1,
            docs_read: local_passages.len(),
            sources,
            passages: local_passages,
            followup_terms: Vec::new(),
            full_dossier,
            stats_pill: "local audit".to_string(),
        };
    }

    let mut report = run_deep_research(searcher, topic, sub_queries, depth, max_sources, on_progress).await;
    if !local_passages.is_empty() {
        let local_count = local_passages.len();
        let mut combined = local_passages.clone();
        combined.extend(report.passages);
        report.passages = combined;
        report.docs_read += local_count;
        for p in local_passages {
            report.sources.insert(
                0,
                SearchResult {
                    title: p.title,
                    url: p.url,
                    snippet: p.text,
                },
            );
        }
        report.full_dossier = build_full_dossier(
            topic,
            report.rounds_run,
            report.docs_read,
            &report.sources,
            &report.passages,
            &report.followup_terms,
        );
        report.stats_pill = format!("{} + local", report.stats_pill);
    }
    report
}

/// Multi-round recursive semantic research pipeline (capped cleanly at 35s total).
pub async fn run_deep_research<F>(
    searcher: &WebSearcher,
    topic: &str,
    sub_queries: &[String],
    depth: u8,
    max_sources: usize,
    mut on_progress: F,
) -> DeepResearchReport
where
    F: FnMut(String),
{
    let started = Instant::now();
    let deadline = started + Duration::from_secs(35);
    let target_depth = depth.clamp(1, 3);
    let source_cap = max_sources.clamp(4, 12);

    // Round 1: Multi-engine discovery (including Context7 docs)
    on_progress(format!("round 1/{target_depth} · searching"));
    let mut r1_queries: Vec<(String, String)> = vec![
        ("web".to_string(), topic.to_string()),
        ("context7".to_string(), topic.to_string()),
        ("github".to_string(), topic.to_string()),
        ("qa".to_string(), topic.to_string()),
    ];
    let lower_topic = topic.to_lowercase();
    if [
        "linux", "fedora", "arch", "ubuntu", "systemd", "flatpak", "wayland", "pipewire", "grub",
    ]
    .iter()
    .any(|k| lower_topic.contains(k))
    {
        r1_queries.push(("archwiki".to_string(), topic.to_string()));
    }
    if [
        "news", "latest", "2025", "2026", "release", "новост", "сегодня", "релиз", "верси",
    ]
    .iter()
    .any(|k| lower_topic.contains(k))
    {
        r1_queries.push(("news".to_string(), topic.to_string()));
    }
    for sq in sub_queries.iter().take(3) {
        let trimmed = sq.trim();
        if !trimmed.is_empty() {
            r1_queries.push(("web".to_string(), trimmed.to_string()));
        }
    }

    let r1_futs = r1_queries.iter().map(|(scope, q)| {
        let s = searcher.clone();
        let sc = scope.clone();
        let query = q.clone();
        async move { s.search(&query, Some(&sc)).await.unwrap_or_default() }
    });
    let mut all_sources: Vec<SearchResult> = Vec::new();
    for batch in futures_join_all(r1_futs).await {
        all_sources.extend(batch);
    }
    let mut ranked_sources = rank_search_results(topic, all_sources);
    let mut rounds_run = 1u8;
    let mut visited: HashSet<String> = HashSet::new();
    let mut all_passages: Vec<ScoredPassage> = Vec::new();
    let mut outgoing_candidates: Vec<SearchResult> = Vec::new();
    let mut docs_read = 0usize;

    // Seed passage list from high-signal snippets in case page fetches fail
    for s in ranked_sources.iter().take(6) {
        if s.snippet.trim().chars().count() >= 30 {
            all_passages.push(ScoredPassage {
                url: s.url.clone(),
                title: s.title.clone(),
                text: s.snippet.clone(),
                score: semantic_score(topic, &format!("{} {}", s.title, s.snippet))
                    + domain_authority_bonus(&s.url) * 0.5,
            });
        }
    }

    // ── Round 2: Primary document reading & semantic passage mining ─────────
    if target_depth >= 2 && Instant::now() < deadline && !ranked_sources.is_empty() {
        let to_read = pick_diverse_urls(&ranked_sources, &visited, 4.min(source_cap));
        if !to_read.is_empty() {
            on_progress(format!(
                "round 2/{target_depth} · reading {} docs",
                to_read.len()
            ));
            for r in &to_read {
                visited.insert(normalize_url(&r.url));
            }
            let futs = to_read.iter().map(|r| {
                let s = searcher.clone();
                let url = r.url.clone();
                let title = r.title.clone();
                async move {
                    let res = s.fetch_page_with_links(&url).await;
                    (url, title, res)
                }
            });
            for (url, title, res) in futures_join_all(futs).await {
                if let Ok((text, links)) = res {
                    docs_read += 1;
                    let mined = extract_top_passages(topic, &url, &title, &text, 3);
                    all_passages.extend(mined);
                    for (href, anchor) in links {
                        let norm = normalize_url(&href);
                        if !visited.contains(&norm) && anchor.chars().count() >= 4 {
                            let lsc = semantic_score(topic, &format!("{anchor} {href}"));
                            if lsc >= 0.16 {
                                outgoing_candidates.push(SearchResult {
                                    title: anchor,
                                    url: href,
                                    snippet: format!("cited by {title}"),
                                });
                            }
                        }
                    }
                }
            }
            rounds_run = 2.min(target_depth);
        }
    }

    // ── Round 3: Recursive follow-up search & citation traversal ────────────
    let followup_terms = extract_followup_terms(topic, &all_passages, 4);
    if target_depth >= 3 && Instant::now() < deadline {
        on_progress(format!("round {target_depth}/{target_depth} · recursive follow-up"));

        let mut follow_queries = Vec::new();
        for term in followup_terms.iter().take(2) {
            follow_queries.push(format!("{topic} {term}"));
        }
        let fq_futs = follow_queries.iter().map(|q| {
            let s = searcher.clone();
            let query = q.clone();
            async move { s.search(&query, Some("web")).await.unwrap_or_default() }
        });
        for batch in futures_join_all(fq_futs).await {
            ranked_sources.extend(batch);
        }
        ranked_sources.extend(outgoing_candidates.drain(..));
        ranked_sources = rank_search_results(topic, ranked_sources);

        let follow_urls = pick_diverse_urls(&ranked_sources, &visited, 3);
        if !follow_urls.is_empty() && Instant::now() < deadline {
            for r in &follow_urls {
                visited.insert(normalize_url(&r.url));
            }
            let futs = follow_urls.iter().map(|r| {
                let s = searcher.clone();
                let url = r.url.clone();
                let title = r.title.clone();
                async move {
                    let res = s.fetch_page_with_links(&url).await;
                    (url, title, res)
                }
            });
            for (url, title, res) in futures_join_all(futs).await {
                if let Ok((text, links)) = res {
                    docs_read += 1;
                    all_passages.extend(extract_top_passages(topic, &url, &title, &text, 2));
                    if target_depth == 3 {
                        for (href, anchor) in links {
                            let norm = normalize_url(&href);
                            if !visited.contains(&norm) && anchor.chars().count() >= 4 {
                                let lsc = semantic_score(topic, &format!("{anchor} {href}"));
                                if lsc >= 0.22 {
                                    outgoing_candidates.push(SearchResult {
                                        title: anchor,
                                        url: href,
                                        snippet: format!("deep citation from {title}"),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        // Depth 3: one last tight citation fetch pass if time remains
        if target_depth == 3 && !outgoing_candidates.is_empty() && started.elapsed() < Duration::from_secs(16) {
            let ranked_cit = rank_search_results(topic, outgoing_candidates);
            let deep_urls = pick_diverse_urls(&ranked_cit, &visited, 2);
            if !deep_urls.is_empty() {
                for r in &deep_urls {
                    visited.insert(normalize_url(&r.url));
                }
                let futs = deep_urls.iter().map(|r| {
                    let s = searcher.clone();
                    let url = r.url.clone();
                    let title = r.title.clone();
                    async move {
                        let res = s.fetch_page_with_links(&url).await;
                        (url, title, res)
                    }
                });
                for (url, title, res) in futures_join_all(futs).await {
                    if let Ok((text, _)) = res {
                        docs_read += 1;
                        all_passages.extend(extract_top_passages(topic, &url, &title, &text, 2));
                    }
                }
                ranked_sources.extend(deep_urls);
                ranked_sources = rank_search_results(topic, ranked_sources);
            }
        }
        rounds_run = target_depth;
    }

    let final_sources: Vec<SearchResult> = ranked_sources.into_iter().take(source_cap).collect();
    let final_passages = dedupe_passages(all_passages, 14);
    let full_dossier = build_full_dossier(
        topic,
        rounds_run,
        docs_read,
        &final_sources,
        &final_passages,
        &followup_terms,
    );
    let stats_pill = format!(
        "{rounds_run} rounds · {docs_read} docs · {} sources",
        final_sources.len()
    );

    DeepResearchReport {
        topic: topic.to_string(),
        rounds_run,
        docs_read,
        sources: final_sources,
        passages: final_passages,
        followup_terms,
        full_dossier,
        stats_pill,
    }
}

/// Zero-dependency concurrent future joiner via `tokio::spawn` (keeps binary tiny, no `futures` crate needed).
async fn futures_join_all<I, F, T>(futs: I) -> Vec<T>
where
    I: IntoIterator<Item = F>,
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handles: Vec<_> = futs.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(val) = h.await {
            out.push(val);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_score_handles_english_and_cyrillic_inflections() {
        let en_rel = semantic_score(
            "gnome shell blur extensions fedora",
            "Blur My Shell extension adds translucent blur to GNOME Shell panels and overview on Fedora.",
        );
        let en_bad = semantic_score(
            "gnome shell blur extensions fedora",
            "Best sourdough bread baking recipes with flour, yeast, and oven temperatures.",
        );
        assert!(en_rel > en_bad + 0.25, "en_rel={en_rel:.3} en_bad={en_bad:.3}");

        let ru_rel = semantic_score(
            "отключить турбобуст процессора linux",
            "Инструкция по отключению турбобуста процессора Intel через intel_pstate в Linux.",
        );
        let ru_bad = semantic_score(
            "отключить турбобуст процессора linux",
            "Рецепт домашней пиццы с томатным соусом, моцареллой и базиликом.",
        );
        assert!(ru_rel > ru_bad + 0.25, "ru_rel={ru_rel:.3} ru_bad={ru_bad:.3}");
    }

    #[test]
    fn rank_search_results_dedupes_urls_and_boosts_authority() {
        let raw = vec![
            SearchResult {
                title: "Random blog GNOME blur".into(),
                url: "https://example.com/gnome-blur".into(),
                snippet: "GNOME blur extension guide".into(),
            },
            SearchResult {
                title: "GNOME blur extension guide".into(),
                url: "https://wiki.archlinux.org/title/GNOME/".into(),
                snippet: "GNOME blur extension guide".into(),
            },
            SearchResult {
                title: "Duplicate arch wiki".into(),
                url: "https://www.archlinux.org/".into(),
                snippet: "Unrelated".into(),
            },
            SearchResult {
                title: "Duplicate example".into(),
                url: "https://www.example.com/gnome-blur/#top".into(),
                snippet: "GNOME blur extension guide".into(),
            },
        ];
        let ranked = rank_search_results("gnome blur extension guide", raw);
        assert_eq!(ranked.len(), 3, "expected normalized URL deduplication: {ranked:?}");
        assert!(ranked[0].url.contains("archlinux.org"), "expected authority boost first: {ranked:?}");
    }

    #[test]
    fn passage_chunking_filters_near_duplicates_and_extracts_followup_terms() {
        let text = "Blur My Shell is a GNOME Shell extension supporting Fedora 45 and Mutter compositor effects. ".repeat(12)
            + "For rounded corners, install Rounded-Window-Corners-Reborn alongside Dash-to-Dock on GNOME 48.";
        let passages = extract_top_passages("gnome shell blur extension", "https://github.com/aunetx/blur-my-shell", "Blur My Shell", &text, 5);
        assert!(!passages.is_empty());
        assert!(passages.len() <= 5);
        for i in 0..passages.len() {
            for j in (i + 1)..passages.len() {
                assert!(trigram_cosine(&passages[i].text, &passages[j].text) <= 0.80);
            }
        }
        let terms = extract_followup_terms("gnome shell", &passages, 4);
        assert!(!terms.is_empty(), "expected salient followup entities: {terms:?}");
        assert!(!terms.contains(&"gnome".to_string()));
        assert!(!terms.contains(&"shell".to_string()));
    }

    #[test]
    fn normalize_url_strips_www_slash_and_fragment() {
        assert_eq!(
            normalize_url("HTTPS://www.ArchLinux.org/title/GNOME/#Tips"),
            "https://archlinux.org/title/GNOME"
        );
    }
}
