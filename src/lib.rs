mod action_icons;
mod feed;
mod parser;
mod widget;

use crate::feed::{
    collect_visible_items, merge_fetched_items, parse_feeds_setting, trim_read_links, FeedConfig,
    FeedItem, MAX_READ_LINKS,
};
use crate::parser::{extract_host_port, extract_origin, parse_feed};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use wox_plugin::{
    export_wox_plugin, Context, HttpFetchBatchOption, HttpFetchOption, InitParams,
    ListNetworkPermissionsOption, NetworkPermissionRequestOption, OpenUrlOption, PluginResult,
    Query, QueryResponse, QueryResult, QueryResultRestore, QueryResultTail, ReadCacheOption,
    RefreshQueryParam, RestoreQueryResultRequest, SetSettingOption, WoxApi, WoxImage, WoxPlugin,
    WriteCacheOption,
};

const CACHE_ITEMS_KEY: &str = "feed_items.json";
const CACHE_SYNC_KEY: &str = "sync_state.json";
const SETTING_READ_LINKS: &str = "readLinks";
const SETTING_LEGACY_ITEMS: &str = "feedItems";

#[derive(Default)]
struct PluginState {
    feeds: Vec<FeedConfig>,
    primary_action: String,
    items: Vec<FeedItem>,
    read_links: Vec<String>,
    last_sync_by_url: HashMap<String, i64>,
    blocked_redirect_hosts: HashSet<String>,
}

static STATE: OnceLock<Mutex<PluginState>> = OnceLock::new();

fn state() -> &'static Mutex<PluginState> {
    STATE.get_or_init(|| Mutex::new(PluginState::default()))
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn allowed_host_set(ctx: &Context, api: &WoxApi) -> HashSet<String> {
    let res = api.list_network_permissions(ctx, ListNetworkPermissionsOption::default());
    res.manifest_hosts
        .into_iter()
        .chain(res.granted_hosts)
        .map(|h| h.to_ascii_lowercase())
        .collect()
}

fn ungranted_hosts(
    feeds: &[FeedConfig],
    allowed: &HashSet<String>,
    blocked_redirects: &HashSet<String>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for feed in feeds {
        if let Some(host) = extract_host_port(&feed.url) {
            if !allowed.contains(&host) && seen.insert(host.clone()) {
                out.push(host);
            }
        }
    }
    for host in blocked_redirects {
        let lower = host.to_ascii_lowercase();
        if !allowed.contains(&lower) && seen.insert(lower.clone()) {
            out.push(lower);
        }
    }
    out
}

// A feed can appear in several subscriptions with different intervals.
fn due_feeds(st: &PluginState, allowed: &HashSet<String>, now: i64) -> Vec<FeedConfig> {
    let mut seen = HashSet::new();
    st.feeds
        .iter()
        .filter(|feed| {
            let last = st.last_sync_by_url.get(&feed.url).copied().unwrap_or(0);
            now - last >= feed.effective_refresh_minutes() * 60
                && extract_host_port(&feed.url).is_some_and(|host| allowed.contains(&host))
                && seen.insert(feed.url.as_str())
        })
        .cloned()
        .collect()
}

fn sync_feeds_subset(ctx: &Context, api: &WoxApi, target_feeds: &[FeedConfig]) {
    if target_feeds.is_empty() {
        return;
    }
    let requests: Vec<HttpFetchOption> = target_feeds
        .iter()
        .map(|f| HttpFetchOption::new(&f.url).timeout_ms(10_000))
        .collect();
    let batch = api.http_fetch_batch(ctx, HttpFetchBatchOption::new(requests).max_concurrency(4));
    let now = now_unix();

    let (items_json, sync_json) = {
        let mut st = state().lock().unwrap();
        let read_set: HashSet<String> = st.read_links.iter().cloned().collect();
        for (idx, feed) in target_feeds.iter().enumerate() {
            let Some(resp) = batch.results.get(idx) else {
                continue;
            };
            if !resp.blocked_host.is_empty() {
                st.blocked_redirect_hosts
                    .insert(resp.blocked_host.to_ascii_lowercase());
                continue;
            }
            if !resp.success || resp.status_code < 200 || resp.status_code >= 300 {
                continue;
            }
            if let Some(host) = extract_host_port(&feed.url) {
                st.blocked_redirect_hosts.remove(&host);
            }
            let parsed = parse_feed(&resp.body, now);
            st.items = merge_fetched_items(&st.items, &feed.url, parsed, &read_set);
            st.last_sync_by_url.insert(feed.url.clone(), now);
        }
        let items_json = serde_json::to_string(&st.items).unwrap_or_default();
        let sync_json = serde_json::to_string(&st.last_sync_by_url).unwrap_or_default();
        (items_json, sync_json)
    };

    if !items_json.is_empty() {
        let _ = api.write_cache(ctx, WriteCacheOption::new(CACHE_ITEMS_KEY, items_json));
    }
    if !sync_json.is_empty() {
        let _ = api.write_cache(ctx, WriteCacheOption::new(CACHE_SYNC_KEY, sync_json));
    }
}

fn persist_read_links(ctx: &Context, api: &WoxApi, links: &[String]) {
    if let Ok(json) = serde_json::to_string(links) {
        let _ = api.set_setting(ctx, SetSettingOption::new(SETTING_READ_LINKS, json));
    }
}

fn persist_cached_items(ctx: &Context, api: &WoxApi, items: &[FeedItem]) {
    if let Ok(json) = serde_json::to_string(items) {
        let _ = api.write_cache(ctx, WriteCacheOption::new(CACHE_ITEMS_KEY, json));
    }
}

fn mark_link_as_read(ctx: &Context, api: &WoxApi, link: &str) {
    let (changed, items_snapshot, read_snapshot) = {
        let mut st = state().lock().unwrap();
        let mut changed = false;
        for item in &mut st.items {
            if item.link == link && !item.is_read {
                item.is_read = true;
                changed = true;
            }
        }
        if !st.read_links.iter().any(|l| l == link) {
            st.read_links.push(link.to_string());
            trim_read_links(&mut st.read_links, MAX_READ_LINKS);
            changed = true;
        }
        (changed, st.items.clone(), st.read_links.clone())
    };
    if changed {
        persist_read_links(ctx, api, &read_snapshot);
        persist_cached_items(ctx, api, &items_snapshot);
    }
}

fn mark_feed_as_read(ctx: &Context, api: &WoxApi, feed_url: Option<&str>) {
    let (changed, items_snapshot, read_snapshot) = {
        let mut st = state().lock().unwrap();
        let mut changed = false;
        let mut newly_read = Vec::new();
        for item in &mut st.items {
            let matches = feed_url.map(|u| item.feed_url == u).unwrap_or(true);
            if matches && !item.is_read {
                item.is_read = true;
                newly_read.push(item.link.clone());
                changed = true;
            }
        }
        for link in newly_read {
            if !st.read_links.iter().any(|l| l == &link) {
                st.read_links.push(link);
            }
        }
        trim_read_links(&mut st.read_links, MAX_READ_LINKS);
        (changed, st.items.clone(), st.read_links.clone())
    };
    if changed {
        persist_read_links(ctx, api, &read_snapshot);
        persist_cached_items(ctx, api, &items_snapshot);
    }
}

fn request_and_sync_feeds(
    ctx: &Context,
    api: &WoxApi,
    feeds: &[FeedConfig],
    blocked_redirects: &HashSet<String>,
) {
    let allowed = allowed_host_set(ctx, api);
    let pending = ungranted_hosts(feeds, &allowed, blocked_redirects);
    let mut final_allowed = allowed;
    if !pending.is_empty() {
        let reason = api.get_translation(ctx, "network_permission_reason");
        let req = NetworkPermissionRequestOption::new(pending).with_reason(reason);
        let res = api.request_network_permission(ctx, req);
        for h in res.granted_hosts {
            final_allowed.insert(h.to_ascii_lowercase());
        }
    }
    let allowed_feeds: Vec<FeedConfig> = feeds
        .iter()
        .filter(|f| {
            extract_host_port(&f.url)
                .map(|h| final_allowed.contains(&h))
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    sync_feeds_subset(ctx, api, &allowed_feeds);
}

struct ArticleRenderContext<'a> {
    primary_action: &'a str,
    feeds: &'a [FeedConfig],
    blocked_redirects: &'a HashSet<String>,
    open_label: String,
    mark_read_label: String,
    mark_all_feed_tpl: String,
    mark_all_label: String,
    refresh_label: String,
    secondary_hotkey: &'static str,
}

impl<'a> ArticleRenderContext<'a> {
    fn new(
        ctx: &Context,
        api: &WoxApi,
        primary_action: &'a str,
        feeds: &'a [FeedConfig],
        blocked_redirects: &'a HashSet<String>,
    ) -> Self {
        let secondary_hotkey = if cfg!(target_os = "macos") {
            "Cmd+Enter"
        } else {
            "Ctrl+Enter"
        };
        Self {
            primary_action,
            feeds,
            blocked_redirects,
            open_label: api.get_translation(ctx, "action_open"),
            mark_read_label: api.get_translation(ctx, "action_mark_read"),
            mark_all_feed_tpl: api.get_translation(ctx, "action_mark_all_feed"),
            mark_all_label: api.get_translation(ctx, "action_mark_all"),
            refresh_label: api.get_translation(ctx, "action_refresh"),
            secondary_hotkey,
        }
    }
}

fn build_article_result(
    ctx: &Context,
    api: &WoxApi,
    rctx: &ArticleRenderContext<'_>,
    item: &FeedItem,
    feed: &FeedConfig,
    group: Option<(String, i64)>,
) -> QueryResult {
    let link = item.link.clone();
    let link_for_open = link.clone();
    let link_for_mark = link.clone();
    let feed_url = feed.url.clone();
    let feeds_for_refresh = rctx.feeds.to_vec();
    let blocked_for_refresh = rctx.blocked_redirects.clone();

    let icon = extract_origin(&item.link)
        .map(|origin| {
            WoxImage::url(format!(
                "https://t1.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url={origin}&size=32"
            ))
        })
        .unwrap_or_else(|| WoxImage::relative_path("images/app.svg"));

    let mut open_action = api.action(ctx, rctx.open_label.clone(), move |act_ctx, act_api, _| {
        let _ = act_api.open_url(act_ctx, OpenUrlOption::new(&link_for_open));
        mark_link_as_read(act_ctx, act_api, &link_for_open);
        act_api.refresh_query(
            act_ctx,
            RefreshQueryParam::default().preserve_selected_index(true),
        );
    });
    open_action.icon = WoxImage::svg(action_icons::OPEN);
    open_action.is_default = rctx.primary_action != "mark";
    open_action.hotkey = if open_action.is_default {
        "Enter".into()
    } else {
        rctx.secondary_hotkey.into()
    };

    let mut mark_action = api.action(
        ctx,
        rctx.mark_read_label.clone(),
        move |act_ctx, act_api, _| {
            mark_link_as_read(act_ctx, act_api, &link_for_mark);
            act_api.refresh_query(
                act_ctx,
                RefreshQueryParam::default().preserve_selected_index(true),
            );
        },
    );
    mark_action.icon = WoxImage::svg(action_icons::MARK);
    mark_action.prevent_hide_after_action = true;
    mark_action.is_default = rctx.primary_action == "mark";
    mark_action.hotkey = if mark_action.is_default {
        "Enter".into()
    } else {
        rctx.secondary_hotkey.into()
    };

    let mut mark_feed_action = api.action(
        ctx,
        rctx.mark_all_feed_tpl.replace("{title}", &feed.title),
        move |act_ctx, act_api, _| {
            mark_feed_as_read(act_ctx, act_api, Some(&feed_url));
            act_api.refresh_query(
                act_ctx,
                RefreshQueryParam::default().preserve_selected_index(true),
            );
        },
    );
    mark_feed_action.icon = WoxImage::svg(action_icons::MARK_FEED);
    mark_feed_action.prevent_hide_after_action = true;

    let mut mark_all_action = api.action(
        ctx,
        rctx.mark_all_label.clone(),
        move |act_ctx, act_api, _| {
            mark_feed_as_read(act_ctx, act_api, None);
            act_api.refresh_query(
                act_ctx,
                RefreshQueryParam::default().preserve_selected_index(true),
            );
        },
    );
    mark_all_action.icon = WoxImage::svg(action_icons::MARK_ALL);
    mark_all_action.prevent_hide_after_action = true;

    let mut refresh_action = api.action(
        ctx,
        rctx.refresh_label.clone(),
        move |act_ctx, act_api, _| {
            request_and_sync_feeds(act_ctx, act_api, &feeds_for_refresh, &blocked_for_refresh);
            act_api.refresh_query(
                act_ctx,
                RefreshQueryParam::default().preserve_selected_index(true),
            );
        },
    );
    refresh_action.icon = WoxImage::svg(action_icons::REFRESH);
    refresh_action.prevent_hide_after_action = true;

    let restore_data = HashMap::from([
        ("link".to_string(), item.link.clone()),
        ("feedUrl".to_string(), item.feed_url.clone()),
    ]);

    let mut result = QueryResult::new(&item.title)
        .with_id(format!("rss:{}", item.link))
        .with_identity_key(format!("rss:item:{}", item.link))
        .with_restore(QueryResultRestore::new().with_data(restore_data))
        .with_subtitle(&item.date)
        .with_icon(icon)
        .with_score(item.timestamp)
        .with_tails(vec![QueryResultTail::text(feed.title.clone())])
        .with_actions(vec![
            open_action,
            mark_action,
            mark_feed_action,
            mark_all_action,
            refresh_action,
        ]);

    if let Some((group_name, group_score)) = group {
        result = result.with_group(group_name, group_score);
    }

    result
}

#[derive(Default)]
pub struct RssReaderPlugin;

impl WoxPlugin for RssReaderPlugin {
    fn refresh(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: wox_plugin::RefreshOption,
    ) -> PluginResult<wox_plugin::RefreshResult> {
        if option.scheduled {
            // Background sync never prompts for ungranted hosts.
            let allowed = allowed_host_set(ctx, api);
            let feeds = due_feeds(&state().lock().unwrap(), &allowed, now_unix());
            sync_feeds_subset(ctx, api, &feeds);
        }
        Ok(widget::snapshots(ctx, api, option))
    }

    fn run_widget_action(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: wox_plugin::RunWidgetActionOption,
    ) -> PluginResult<wox_plugin::RunWidgetActionResult> {
        widget::widget_action(ctx, api, option)
    }

    fn init(&mut self, ctx: &Context, api: &WoxApi, _params: InitParams) -> Result<(), String> {
        let feeds_raw = api.get_setting(ctx, "feeds");
        let feeds = parse_feeds_setting(&feeds_raw);
        let primary_action = {
            let v = api.get_setting(ctx, "primaryAction");
            if v.is_empty() {
                "open".to_string()
            } else {
                v
            }
        };

        let mut read_links: Vec<String> = {
            let raw = api.get_setting(ctx, SETTING_READ_LINKS);
            serde_json::from_str(&raw).unwrap_or_default()
        };

        let mut items: Vec<FeedItem> = {
            let cache = api.read_cache(ctx, ReadCacheOption::new(CACHE_ITEMS_KEY));
            if cache.success && cache.found && !cache.data.is_empty() {
                serde_json::from_str(&cache.data).unwrap_or_default()
            } else {
                let legacy = api.get_setting(ctx, SETTING_LEGACY_ITEMS);
                serde_json::from_str(&legacy).unwrap_or_default()
            }
        };
        if read_links.is_empty() && !items.is_empty() {
            for item in &items {
                if item.is_read && !read_links.iter().any(|l| l == &item.link) {
                    read_links.push(item.link.clone());
                }
            }
            trim_read_links(&mut read_links, MAX_READ_LINKS);
        } else if !read_links.is_empty() {
            let read_set: HashSet<&str> = read_links.iter().map(String::as_str).collect();
            for item in &mut items {
                if read_set.contains(item.link.as_str()) {
                    item.is_read = true;
                }
            }
        }

        let last_sync_by_url: HashMap<String, i64> = {
            let cache = api.read_cache(ctx, ReadCacheOption::new(CACHE_SYNC_KEY));
            if cache.success && cache.found && !cache.data.is_empty() {
                serde_json::from_str(&cache.data).unwrap_or_default()
            } else {
                HashMap::new()
            }
        };

        {
            let mut st = state().lock().unwrap();
            st.feeds = feeds;
            st.primary_action = primary_action;
            st.items = items;
            st.read_links = read_links;
            st.last_sync_by_url = last_sync_by_url;
        }

        api.on_setting_changed(ctx, |cb_ctx, cb_api, key, value| {
            if key == "primaryAction" {
                let mut st = state().lock().unwrap();
                st.primary_action = if value.is_empty() {
                    "open".into()
                } else {
                    value
                };
                return;
            }
            if key == "feeds" {
                let new_feeds = parse_feeds_setting(&value);
                let blocked = {
                    let mut st = state().lock().unwrap();
                    st.feeds = new_feeds.clone();
                    st.blocked_redirect_hosts.clear();
                    st.blocked_redirect_hosts.clone()
                };
                request_and_sync_feeds(cb_ctx, cb_api, &new_feeds, &blocked);
            }
        });

        Ok(())
    }

    fn query(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        query: Query,
    ) -> Result<QueryResponse, String> {
        let (feeds, primary_action, items, blocked_redirects) = {
            let st = state().lock().unwrap();
            (
                st.feeds.clone(),
                st.primary_action.clone(),
                st.items.clone(),
                st.blocked_redirect_hosts.clone(),
            )
        };

        let allowed = allowed_host_set(ctx, api);
        let missing_hosts = ungranted_hosts(&feeds, &allowed, &blocked_redirects);

        let mut results = Vec::new();
        if query.search.trim().is_empty() && !missing_hosts.is_empty() {
            let feeds_for_grant = feeds.clone();
            let blocked_for_grant = blocked_redirects.clone();
            let grant_action = api
                .action(
                    ctx,
                    api.get_translation(ctx, "grant_network_permission"),
                    move |act_ctx, act_api, _| {
                        request_and_sync_feeds(
                            act_ctx,
                            act_api,
                            &feeds_for_grant,
                            &blocked_for_grant,
                        );
                        act_api.refresh_query(
                            act_ctx,
                            RefreshQueryParam::default().preserve_selected_index(false),
                        );
                    },
                )
                .with_icon(WoxImage::svg(action_icons::GRANT));
            let prompt = QueryResult::new(api.get_translation(ctx, "network_permission_needed"))
                .with_id("rss-network-permission")
                .with_subtitle(missing_hosts.join(", "))
                .with_icon(WoxImage::relative_path("images/app.svg"))
                .with_score(i64::MAX / 2)
                .with_actions(vec![grant_action]);
            results.push(prompt);
        }

        let visible = collect_visible_items(&items, &feeds, &query.search);
        let unread_count = visible.iter().filter(|v| !v.item.is_read).count();
        let read_count = visible.len() - unread_count;
        let unread_label = api.get_translation(ctx, "group_unread");
        let read_label = api.get_translation(ctx, "group_read");
        let rctx = ArticleRenderContext::new(ctx, api, &primary_action, &feeds, &blocked_redirects);

        for entry in visible {
            let group = if entry.item.is_read {
                (format!("{read_label} ({read_count})"), 0)
            } else {
                (format!("{unread_label} ({unread_count})"), 10)
            };
            results.push(build_article_result(
                ctx,
                api,
                &rctx,
                entry.item,
                entry.feed,
                Some(group),
            ));
        }

        Ok(QueryResponse::from_results(results))
    }

    fn restore_query_result(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        request: RestoreQueryResultRequest,
    ) -> PluginResult<Option<QueryResult>> {
        let link = request
            .data
            .get("link")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| request.identity_key.strip_prefix("rss:item:"))
            .unwrap_or("");
        if link.is_empty() {
            return Ok(None);
        }

        let (feeds, primary_action, items, blocked_redirects) = {
            let st = state().lock().unwrap();
            (
                st.feeds.clone(),
                st.primary_action.clone(),
                st.items.clone(),
                st.blocked_redirect_hosts.clone(),
            )
        };

        let Some(item) = items.into_iter().find(|i| i.link == link) else {
            return Ok(None);
        };
        let Some(feed) = feeds.iter().find(|f| f.url == item.feed_url).cloned() else {
            return Ok(None);
        };

        let rctx = ArticleRenderContext::new(ctx, api, &primary_action, &feeds, &blocked_redirects);
        Ok(Some(build_article_result(
            ctx, api, &rctx, &item, &feed, None,
        )))
    }
}

export_wox_plugin!(RssReaderPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_refresh_respects_grants_and_deduplicates_due_urls() {
        let st = PluginState {
            feeds: parse_feeds_setting(
                r#"[
                {"url":"https://example.com/news","refreshInterval":15},
                {"url":"https://example.com/news","refreshInterval":5},
                {"url":"https://example.com/news","refreshInterval":1},
                {"url":"https://blocked.example/news","refreshInterval":1}
            ]"#,
            ),
            last_sync_by_url: HashMap::from([("https://example.com/news".into(), 1000)]),
            ..Default::default()
        };
        let allowed = HashSet::from(["example.com".into()]);
        assert!(due_feeds(&st, &allowed, 1059).is_empty());
        let feeds = due_feeds(&st, &allowed, 1300);
        assert_eq!(feeds.len(), 1);
        assert_eq!(feeds[0].url, "https://example.com/news");
    }
}
