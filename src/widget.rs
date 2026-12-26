use super::{collect_visible_items, mark_link_as_read, state, PluginState};
use std::collections::HashSet;
use wox_plugin::{
    Context, OpenUrlOption, PluginResult, RefreshOption, RefreshResult, RunWidgetActionOption,
    RunWidgetActionResult, WidgetAction, WidgetEmptyState, WidgetItem, WidgetSnapshot, WoxApi,
};

const ID: &str = "unread-articles";

// The same article can appear in several feeds. The read state is keyed by link.
fn unread_card(state: &PluginState, open_label: &str) -> WidgetSnapshot {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    let mut actions = Vec::new();
    for row in collect_visible_items(&state.items, &state.feeds, "") {
        let link = &row.item.link;
        if row.item.is_read
            || !(link.starts_with("https://") || link.starts_with("http://"))
            || !seen.insert(link)
        {
            continue;
        }
        let action = format!("open/{link}");
        let title = if row.item.title.is_empty() {
            link
        } else {
            &row.item.title
        };
        items.push(WidgetItem {
            id: link.clone(),
            title: title.clone(),
            subtitle: Some(if row.feed.title.is_empty() {
                row.feed.url.clone()
            } else {
                row.feed.title.clone()
            }),
            action_id: Some(action.clone()),
            ..Default::default()
        });
        actions.push(WidgetAction {
            id: action,
            title: open_label.replace("{title}", title),
            toolbar_title: Some("i18n:action_open".into()),
            ..Default::default()
        });
        if items.len() == 12 {
            break;
        }
    }
    WidgetSnapshot {
        items: Some(items),
        actions: Some(actions),
        card_action_ids: Some(vec![]),
        empty_state: Some(WidgetEmptyState {
            title: "i18n:widget_empty".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

// Every surface reads the same unread list after any authorized feed sync.
pub(super) fn snapshots(ctx: &Context, api: &WoxApi, mut option: RefreshOption) -> RefreshResult {
    option.widgets.retain(|item| item.request.widget_id == ID);
    if !option.scheduled && option.widgets.is_empty() {
        return RefreshResult::default();
    }
    let mut instances = option
        .widgets
        .into_iter()
        .chain(option.candidates)
        .map(|item| item.request)
        .filter(|req| req.widget_id == ID)
        .peekable();
    if instances.peek().is_none() {
        return RefreshResult::default();
    }
    let open = api.get_translation(ctx, "widget_open_article");
    let card = unread_card(&state().lock().unwrap(), &open);
    RefreshResult {
        snapshots: instances
            .map(|req| WidgetSnapshot {
                instance_id: req.instance_id,
                ..card.clone()
            })
            .collect(),
    }
}

pub(super) fn widget_action(
    ctx: &Context,
    api: &WoxApi,
    option: RunWidgetActionOption,
) -> PluginResult<RunWidgetActionResult> {
    let Some(link) = option.action_id.strip_prefix("open/") else {
        return Ok(Default::default());
    };
    let available = {
        let st = state().lock().unwrap();
        option.widget_id == ID
            && (link.starts_with("https://") || link.starts_with("http://"))
            && st.items.iter().any(|i| {
                !i.is_read && i.link == link && st.feeds.iter().any(|feed| feed.url == i.feed_url)
            })
    };
    let success = available && api.open_url(ctx, OpenUrlOption::new(link)).success;
    if success {
        mark_link_as_read(ctx, api, link);
    }
    Ok(RunWidgetActionResult { success })
}
