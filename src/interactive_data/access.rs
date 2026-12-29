//! Display-to-layout authorization for player data endpoints.
//!
//! A display may read or write interactive data for its assigned layout, every
//! layout in the same layout set, and every layout reachable from those pages
//! through published navigation widgets (buttons, countdowns, and similar
//! `page_switch` targets). Traversal is cycle-safe and bounded.

use crate::api::ClientRepository;
use crate::models::{Layout, WidgetType};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};

const MAX_REACHABLE_LAYOUTS: usize = 256;
const MAX_LAYOUT_ID_LEN: usize = 256;

fn prop_str<'a>(props: &'a Value, key: &str) -> &'a str {
    props.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn valid_layout_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_LAYOUT_ID_LEN && !id.chars().any(char::is_control)
}

fn push_target(out: &mut Vec<String>, seen: &mut HashSet<String>, value: &str) {
    if valid_layout_id(value) && seen.insert(value.to_string()) {
        out.push(value.to_string());
    }
}

fn collect_targets(props: &Value, keys: &[&str], out: &mut Vec<String>, seen: &mut HashSet<String>) {
    for key in keys {
        push_target(out, seen, prop_str(props, key));
    }
}

fn is_page_switch_action(action: &str) -> bool {
    action.is_empty() || action == "page_switch" || action == "go_back"
}

/// Layout ids a published layout can navigate to through its widgets.
pub(crate) fn navigation_targets(layout: &Layout) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for widget in &layout.widgets {
        let props = &widget.props;
        let action = prop_str(props, "action");
        let expiry = prop_str(props, "expiry_action");
        let widget_switches = matches!(widget.widget_type, WidgetType::Button) && is_page_switch_action(action);
        let countdown_switches = matches!(widget.widget_type, WidgetType::Countdown) && expiry == "page_switch";
        let generic_switch = action == "page_switch"
            || expiry == "page_switch"
            || action == "go_back"
            || prop_str(props, "go_back") == "1"
            || props.get("go_back").and_then(Value::as_bool) == Some(true);
        if widget_switches || countdown_switches || generic_switch {
            collect_targets(
                props,
                &[
                    "targetPageId",
                    "targetLayoutId",
                    "target_layout_id",
                    "expiry_target_layout",
                    "go_back_layout_id",
                    "back_layout_id",
                ],
                &mut out,
                &mut seen,
            );
        }
    }
    out
}

async fn published_or_draft(repo: &ClientRepository, layout_id: &str) -> Result<Option<Layout>, String> {
    if let Some(layout) = repo.get_published_layout(layout_id).await? {
        return Ok(Some(layout));
    }
    repo.get_layout(layout_id).await
}

/// True when `layout_id` is the display's assigned layout, a member of that
/// layout's set, or reachable from those pages by navigation widgets.
pub(crate) async fn display_allows_layout(
    repo: &ClientRepository,
    client_id: &str,
    display_index: i64,
    layout_id: &str,
) -> Result<bool, String> {
    if !valid_layout_id(layout_id) {
        return Ok(false);
    }
    let (assigned, _) = repo.get_display_config(client_id, display_index).await?;
    let Some(assigned) = assigned.filter(|id| valid_layout_id(id)) else {
        return Ok(false);
    };
    if assigned == layout_id {
        return Ok(true);
    }

    let mut seeds = vec![assigned.clone()];
    let sets = repo.get_layout_sets_for_layouts(std::slice::from_ref(&assigned)).await?;
    if let Some(set) = sets.get(&assigned) {
        for item in &set.items {
            if valid_layout_id(&item.layout_id) && !seeds.iter().any(|id| id == &item.layout_id) {
                seeds.push(item.layout_id.clone());
            }
        }
    }
    if seeds.iter().any(|id| id == layout_id) {
        return Ok(true);
    }

    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for seed in seeds {
        if visited.insert(seed.clone()) {
            queue.push_back(seed);
        }
    }

    while let Some(current) = queue.pop_front() {
        if visited.len() > MAX_REACHABLE_LAYOUTS {
            break;
        }
        let Some(layout) = published_or_draft(repo, &current).await? else {
            continue;
        };
        for target in navigation_targets(&layout) {
            if target == layout_id {
                return Ok(true);
            }
            if visited.len() >= MAX_REACHABLE_LAYOUTS {
                break;
            }
            if visited.insert(target.clone()) {
                queue.push_back(target);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Layout, Widget, WidgetType};
    use serde_json::json;

    fn widget(id: &str, widget_type: WidgetType, props: Value) -> Widget {
        Widget { id: id.into(), widget_type, x: 0.0, y: 0.0, w: 10.0, h: 10.0, z: 1, props }
    }

    fn layout(id: &str, widgets: Vec<Widget>) -> Layout {
        serde_json::from_value(json!({
            "id": id,
            "name": id,
            "interactive": true,
            "duration": 15,
            "widgets": widgets,
        }))
        .unwrap()
    }

    #[test]
    fn navigation_targets_read_button_countdown_and_legacy_keys() {
        let page = layout(
            "menu",
            vec![
                widget("go", WidgetType::Button, json!({"action": "page_switch", "targetPageId": "signin"})),
                widget("legacy", WidgetType::Button, json!({"targetLayoutId": "legacy-page"})),
                widget("submit", WidgetType::Button, json!({"action": "submit_page", "targetPageId": "ignored"})),
                widget("sound", WidgetType::Button, json!({"action": "play_sound", "targetPageId": "ignored-sound"})),
                widget("wait", WidgetType::Countdown, json!({"expiry_action": "page_switch", "expiry_target_layout": "after-wait"})),
                widget("idle", WidgetType::Countdown, json!({"expiry_action": "none", "expiry_target_layout": "nope"})),
                widget("back", WidgetType::Button, json!({"action": "go_back", "go_back_layout_id": "menu-home"})),
            ],
        );
        let mut targets = navigation_targets(&page);
        targets.sort();
        assert_eq!(targets, vec!["after-wait", "legacy-page", "menu-home", "signin"]);
    }

    #[test]
    fn navigation_targets_ignore_blank_and_control_ids() {
        let page = layout(
            "menu",
            vec![widget("go", WidgetType::Button, json!({"action": "page_switch", "targetPageId": "bad\nid"}))],
        );
        assert!(navigation_targets(&page).is_empty());
    }

    async fn save_published(repo: &ClientRepository, id: &str, widgets: Vec<Widget>) {
        let page = layout(id, widgets);
        repo.save_layout(&page).await.unwrap();
        repo.publish_layout_revision(&page, Some("tester")).await.unwrap();
    }

    async fn register_display(store: &crate::postgres::PostgresStore, client_id: &str) {
        store
            .register_client(
                &crate::records::ClientRegistration {
                    id: client_id.into(),
                    name: "Lobby".into(),
                    address: "127.0.0.1".into(),
                    role: "player".into(),
                    version: None,
                    uptime_seconds: None,
                    cpu_usage: None,
                    cpu_temp: None,
                    memory_used: None,
                    memory_total: None,
                    disk_used: None,
                    disk_total: None,
                    active_layout_id: None,
                    last_seen: "2026-12-22T00:00:00Z".into(),
                    last_command_result: None,
                    last_command_at: None,
                    installer_detected_max_displays: None,
                    touch_binding: None,
                    theme: None,
                    max_displays: None,
                    client_auth_token_hash: None,
                },
                &[crate::records::ClientDisplayRegistration {
                    display_index: 0,
                    connector: Some("HDMI-A-1".into()),
                    label: Some("Display 0".into()),
                    width: Some(1920),
                    height: Some(1080),
                    refresh_rate: Some(60.0),
                    enabled: Some(true),
                    last_error: None,
                    display_key: None,
                    gpu: None,
                    gpu_driver: None,
                    drm_device: None,
                }],
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn display_authorization_follows_one_and_two_hop_navigation() {
        let store = crate::test_db::store().await;
        register_display(&store, "nav-client").await;
        let repo = ClientRepository::Postgres(store.clone());
        save_published(
            &repo,
            "menu",
            vec![widget("go", WidgetType::Button, json!({"action": "page_switch", "targetPageId": "signin"}))],
        )
        .await;
        save_published(
            &repo,
            "signin",
            vec![widget("next", WidgetType::Countdown, json!({"expiry_action": "page_switch", "expiry_target_layout": "confirm"}))],
        )
        .await;
        save_published(&repo, "confirm", vec![]).await;
        save_published(&repo, "secret", vec![]).await;
        repo.set_display_layout("nav-client", 0, Some("menu")).await.unwrap();

        assert!(display_allows_layout(&repo, "nav-client", 0, "menu").await.unwrap());
        assert!(display_allows_layout(&repo, "nav-client", 0, "signin").await.unwrap(), "one hop via button");
        assert!(display_allows_layout(&repo, "nav-client", 0, "confirm").await.unwrap(), "two hops via countdown");
        assert!(!display_allows_layout(&repo, "nav-client", 0, "secret").await.unwrap(), "unrelated layout stays forbidden");
    }

    #[tokio::test]
    async fn display_authorization_is_cycle_safe_and_keeps_layout_sets() {
        let store = crate::test_db::store().await;
        register_display(&store, "cycle-client").await;
        let repo = ClientRepository::Postgres(store.clone());
        save_published(
            &repo,
            "page-a",
            vec![widget("to-b", WidgetType::Button, json!({"action": "page_switch", "targetPageId": "page-b"}))],
        )
        .await;
        save_published(
            &repo,
            "page-b",
            vec![widget("to-a", WidgetType::Button, json!({"action": "page_switch", "targetPageId": "page-a"}))],
        )
        .await;
        save_published(&repo, "page-c", vec![]).await;
        save_published(&repo, "set-peer", vec![]).await;
        store
            .create_layout_set(&crate::models::LayoutSetWithItems {
                id: "cycle-set".into(),
                name: "Cycle set".into(),
                shuffle: false,
                dwell_secs: 15,
                items: vec![
                    crate::models::LayoutSetEntry {
                        id: "cycle-set-a".into(),
                        layout_set_id: "cycle-set".into(),
                        layout_id: "page-a".into(),
                        position: 0,
                        interval_secs: Some(15),
                        transition: None,
                    publish_at: None,
                    expires_at: None,
                    },
                    crate::models::LayoutSetEntry {
                        id: "cycle-set-peer".into(),
                        layout_set_id: "cycle-set".into(),
                        layout_id: "set-peer".into(),
                        position: 1,
                        interval_secs: Some(15),
                        transition: None,
                    publish_at: None,
                    expires_at: None,
                    },
                ],
                created_at: "2026-12-22T00:00:00Z".into(),
                updated_at: "2026-12-22T00:00:00Z".into(),
            })
            .await
            .unwrap();
        repo.set_display_layout("cycle-client", 0, Some("page-a")).await.unwrap();

        let started = std::time::Instant::now();
        assert!(display_allows_layout(&repo, "cycle-client", 0, "page-b").await.unwrap());
        assert!(display_allows_layout(&repo, "cycle-client", 0, "page-a").await.unwrap());
        assert!(display_allows_layout(&repo, "cycle-client", 0, "set-peer").await.unwrap());
        assert!(!display_allows_layout(&repo, "cycle-client", 0, "page-c").await.unwrap());
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "A → B → A must not loop");
    }
}
