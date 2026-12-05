use crate::parser::ParsedFeedItem;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};

pub const MAX_CACHED_ITEMS_PER_FEED: usize = 100;
pub const MAX_READ_LINKS: usize = 2000;

fn deserialize_u64_lenient<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Number(n) => Ok(n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(0)),
        serde_json::Value::String(s) => Ok(s.trim().parse::<u64>().unwrap_or(0)),
        _ => Ok(0),
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedConfig {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default, deserialize_with = "deserialize_u64_lenient")]
    pub refresh_interval: u64,
    #[serde(default, deserialize_with = "deserialize_u64_lenient")]
    pub max_items: u64,
}

impl FeedConfig {
    pub fn effective_refresh_minutes(&self) -> i64 {
        if self.refresh_interval == 0 {
            15
        } else {
            self.refresh_interval as i64
        }
    }

    pub fn effective_max_items(&self) -> usize {
        if self.max_items == 0 {
            20
        } else {
            self.max_items as usize
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedItem {
    pub feed_url: String,
    pub link: String,
    pub title: String,
    pub date: String,
    #[serde(default)]
    pub timestamp: i64,
    #[serde(default)]
    pub is_read: bool,
}

pub fn parse_feeds_setting(raw: &str) -> Vec<FeedConfig> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<FeedConfig>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| !f.url.trim().is_empty())
        .collect()
}

pub fn merge_fetched_items(
    existing: &[FeedItem],
    feed_url: &str,
    parsed: Vec<ParsedFeedItem>,
    read_links: &HashSet<String>,
) -> Vec<FeedItem> {
    let mut by_link: HashMap<String, FeedItem> = HashMap::new();
    let mut others = Vec::new();

    for item in existing {
        if item.feed_url == feed_url {
            by_link.insert(item.link.clone(), item.clone());
        } else {
            others.push(item.clone());
        }
    }

    for p in parsed {
        if p.link.is_empty() {
            continue;
        }
        let is_read = by_link
            .get(&p.link)
            .map(|e| e.is_read)
            .unwrap_or(false)
            || read_links.contains(&p.link);
        by_link.insert(
            p.link.clone(),
            FeedItem {
                feed_url: feed_url.to_string(),
                link: p.link,
                title: p.title,
                date: p.date_display,
                timestamp: p.timestamp,
                is_read,
            },
        );
    }

    let mut feed_items: Vec<FeedItem> = by_link.into_values().collect();
    feed_items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    feed_items.truncate(MAX_CACHED_ITEMS_PER_FEED);

    others.extend(feed_items);
    others.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));

    let mut global_seen = HashSet::new();
    others.retain(|item| global_seen.insert(item.link.clone()));
    others
}

pub struct DisplayFeedItem<'a> {
    pub item: &'a FeedItem,
    pub feed: &'a FeedConfig,
}

pub fn collect_visible_items<'a>(
    items: &'a [FeedItem],
    feeds: &'a [FeedConfig],
    search: &str,
) -> Vec<DisplayFeedItem<'a>> {
    let feed_map: HashMap<&str, &FeedConfig> = feeds.iter().map(|f| (f.url.as_str(), f)).collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut visible = Vec::new();
    let term = search.trim().to_ascii_lowercase();

    for item in items {
        let Some(feed) = feed_map.get(item.feed_url.as_str()).copied() else {
            continue;
        };
        let count = counts.entry(feed.url.as_str()).or_insert(0);
        if *count >= feed.effective_max_items() {
            continue;
        }
        *count += 1;
        if !term.is_empty() && !item.title.to_ascii_lowercase().contains(&term) {
            continue;
        }
        visible.push(DisplayFeedItem { item, feed });
    }
    visible.sort_by(|a, b| b.item.timestamp.cmp(&a.item.timestamp));
    visible
}

pub fn trim_read_links(read_links: &mut Vec<String>, limit: usize) {
    if read_links.len() > limit {
        let drain_count = read_links.len() - limit;
        read_links.drain(0..drain_count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_table_feeds_with_string_numbers() {
        let raw = r#"[{"title":"V2EX","url":"https://www.v2ex.com/index.xml","refreshInterval":"15","maxItems":"10"}]"#;
        let feeds = parse_feeds_setting(raw);
        assert_eq!(feeds.len(), 1);
        assert_eq!(feeds[0].effective_refresh_minutes(), 15);
        assert_eq!(feeds[0].effective_max_items(), 10);
    }

    #[test]
    fn merges_deduplicates_and_respects_max_items() {
        let feed = FeedConfig {
            title: "Blog".into(),
            url: "https://example.com/rss".into(),
            refresh_interval: 10,
            max_items: 1,
        };
        let read_links: HashSet<String> = ["https://example.com/1".to_string()].into_iter().collect();
        let merged = merge_fetched_items(
            &[],
            &feed.url,
            vec![
                ParsedFeedItem {
                    title: "Old".into(),
                    link: "https://example.com/1".into(),
                    date_display: "2026-12-04 00:00:00".into(),
                    timestamp: 100,
                },
                ParsedFeedItem {
                    title: "New".into(),
                    link: "https://example.com/2".into(),
                    date_display: "2026-12-05 00:00:00".into(),
                    timestamp: 200,
                },
            ],
            &read_links,
        );
        assert_eq!(merged.len(), 2);
        assert!(!merged[0].is_read);
        assert!(merged[1].is_read);

        let feeds = [feed];
        let visible = collect_visible_items(&merged, &feeds, "");
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].item.title, "New");
    }
}
