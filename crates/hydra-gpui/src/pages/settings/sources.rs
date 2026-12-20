//! The download sources: the list, the add modal and the sync, add and
//! remove actions.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MotionDurationExt,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Transformation, Window, div,
    prelude::*, px, radians, svg,
};
use gpui_elements::editable_text::{EditableTextState, TextChanged};
use hydra_core::api::Options;
use hydra_db::keys;
use serde_json::{Value, json};

use super::SettingsPage;
use crate::app::{self, tr};
use crate::assets::icon;
use crate::components::modal::{self, Confirm, ModalAnim, ModalSpec, modal_frame};
use crate::components::text_field::{FieldTheme, text_field, text_state};
use crate::components::{ButtonTheme, button, toast};
use crate::nav::NavEvent;
use crate::theme::{self, hex, white};
use crate::ui_thread;

pub struct AddSource {
    pub anim: ModalAnim,
    field: Entity<EditableTextState>,
    error: Option<SharedString>,
    busy: bool,
    bulk: bool,
    results: Vec<String>,
    _sub: gpui::Subscription,
}

fn pending(source: &Value) -> bool {
    matches!(
        source.get("status").and_then(Value::as_str),
        Some("PENDING_MATCHING") | Some("MATCHING")
    )
}

fn id_of(v: &Value) -> String {
    v.get("id")
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string())
        })
        .unwrap_or_default()
}

/// The stored sources, newest first (by createdAt).
fn stored_sources() -> Vec<Value> {
    let mut list: Vec<Value> = app::db().values(keys::DOWNLOAD_SOURCES).unwrap_or_default();
    let at = |v: &Value| {
        v.get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    list.sort_by_key(|v| std::cmp::Reverse(at(v)));
    list
}

/// An absolute http(s) or ftp URL: a host with a dot, no spaces.
fn valid_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ftp"
    ) && host.contains('.')
        && !url.contains(' ')
}

fn batch_entries(text: &str) -> Vec<&str> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect()
}

fn source_key(input: &str) -> Option<String> {
    if input.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let mut url = reqwest::Url::parse(input).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host()
        || !url.username().is_empty() || url.password().is_some()
    {
        return None;
    }
    url.set_fragment(None);
    Some(url.to_string())
}

impl SettingsPage {
    /// Signed in with an active subscription.
    fn subscribed(cx: &gpui::App) -> bool {
        let s = app::session(cx).read(cx);
        s.signed_in && s.has_subscription
    }

    /// Fill the list (and poll every 5s while a source is being matched).
    pub(super) fn refresh_sources(&mut self, cx: &mut Context<Self>) {
        self.sources = stored_sources();
        self.sources_loaded = true;
        let any_pending = self.sources.iter().any(pending);
        if any_pending && self.sources_poll.is_none() && self.category == "download_sources" {
            self.sources_poll = Some(cx.spawn(async move |page, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let Ok(keep) = page.update(cx, |page, cx| {
                        if page.category != "download_sources" {
                            page.sources_poll = None;
                            return false;
                        }
                        page.sync_sources(false, cx);
                        true
                    }) else {
                        return;
                    };
                    if !keep {
                        return;
                    }
                }
            }));
        } else if !any_pending {
            self.sources_poll = None;
        }
        cx.notify();
    }

    /// POST /download-sources/sync { ids }, merged into
    /// the stored ones.
    fn sync_sources(&mut self, manual: bool, cx: &mut Context<Self>) {
        if manual {
            self.sources_syncing = true;
        }
        let (db, api) = (app::db(), app::api());
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "sources-sync",
            move || {
                let stored: Vec<Value> = db.values(keys::DOWNLOAD_SOURCES).unwrap_or_default();
                let ids: Vec<Value> = stored.iter().filter_map(|s| s.get("id").cloned()).collect();
                let result = api.post(
                    "/download-sources/sync",
                    &json!({ "ids": ids }),
                    Options::public(),
                );
                if let Ok(Value::Array(updated)) = &result {
                    for source in updated {
                        let Some(id) = source.get("id") else { continue };
                        let key = id
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| id.to_string());
                        let mut merged = stored
                            .iter()
                            .find(|s| s.get("id") == Some(id))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        if let (Some(merged), Some(source)) =
                            (merged.as_object_mut(), source.as_object())
                        {
                            for (k, v) in source {
                                merged.insert(k.clone(), v.clone());
                            }
                        }
                        let _ = db.put_in(keys::DOWNLOAD_SOURCES, &key, &merged);
                    }
                }
                result.is_ok()
            },
            move |ok, cx| {
                let _ = weak.update(cx, |page, cx| {
                    if manual {
                        page.sources_syncing = false;
                        if ok {
                            toast::success(tr("settings.download_sources_synced_successfully"), cx);
                        }
                    }
                    if !ok {
                        log::error!("Failed to sync download sources");
                    }
                    page.refresh_sources(cx);
                });
            },
        );
        cx.notify();
    }

    /// Removes the source `id`, or all of them (None).
    fn remove_source(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        let all = id.is_none();
        self.sources_removing = true;
        let subscribed = Self::subscribed(cx);
        let (db, api) = (app::db(), app::api());
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "sources-remove",
            move || {
                if subscribed {
                    let mut query = format!("all={all}");
                    if let Some(id) = &id {
                        query.push_str(&format!("&downloadSourceId={id}"));
                    }
                    let _ = api.delete(
                        &format!("/profile/download-sources?{query}"),
                        Options::default(),
                    );
                }
                match &id {
                    Some(id) => {
                        let _ = db.delete_in(keys::DOWNLOAD_SOURCES, id);
                    }
                    None => {
                        for (key, _) in db
                            .entries::<Value>(keys::DOWNLOAD_SOURCES)
                            .unwrap_or_default()
                        {
                            let _ = db.delete_in(keys::DOWNLOAD_SOURCES, &key);
                        }
                    }
                }
            },
            move |_, cx| {
                toast::success(
                    tr(if all {
                        "settings.removed_all_download_sources"
                    } else {
                        "settings.removed_download_source"
                    }),
                    cx,
                );
                let _ = weak.update(cx, |page, cx| {
                    page.sources_removing = false;
                    page.refresh_sources(cx);
                });
            },
        );
        cx.notify();
    }

    /// The add modal (`url` prefilled from a hydralauncher:// link).
    pub(super) fn open_add_source(&mut self, url: &str, cx: &mut Context<Self>) {
        let field = text_state(cx);
        field.update(cx, |t, cx| t.emplace(url, cx));
        let sub = cx.subscribe(&field, |page: &mut SettingsPage, _, _: &TextChanged, cx| {
            if let Some(a) = page.add_source.as_mut() {
                a.error = None;
                a.results.clear();
            }
            cx.notify();
        });
        self.add_source = Some(AddSource {
            anim: ModalAnim::opening(),
            field,
            error: None,
            busy: false,
            bulk: false,
            results: Vec::new(),
            _sub: sub,
        });
        cx.notify();
    }

    fn close_add_source(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = self.add_source.as_mut().filter(|a| !a.busy) {
            a.anim.close();
        }
        cx.notify();
    }

    /// POST /download-sources (and the profile's list for
    /// subscribers), then store it.
    fn submit_add_source(&mut self, cx: &mut Context<Self>) {
        let subscribed = Self::subscribed(cx);
        let Some(a) = self.add_source.as_mut().filter(|a| !a.busy) else {
            return;
        };
        let url = a.field.read(cx).as_str().trim().to_string();
        if url.is_empty() {
            a.error = Some(tr("settings.required_field"));
            cx.notify();
            return;
        }
        let bulk = a.bulk;
        if !bulk && !valid_url(&url) {
            a.error = Some(tr("settings.must_be_valid_url"));
            cx.notify();
            return;
        }
        if bulk && batch_entries(&url).len() > 100 {
            a.error = Some("Add up to 100 source addresses at a time.".into());
            cx.notify();
            return;
        }
        a.busy = true;
        a.results.clear();
        let (db, api) = (app::db(), app::api());
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "sources-add",
            move || {
                let stored: Vec<Value> = db.values(keys::DOWNLOAD_SOURCES).unwrap_or_default();
                let mut known: std::collections::HashSet<_> = stored.iter()
                    .filter_map(|v| v.get("url")?.as_str())
                    .map(|s| source_key(s).unwrap_or_else(|| s.to_owned())).collect();
                let mut ids: std::collections::HashSet<_> = stored.iter().map(id_of).collect();
                let mut seen = std::collections::HashSet::new();
                let mut results = Vec::new();
                let mut added = 0;
                let entries = if bulk { batch_entries(&url) } else { vec![url.as_str()] };
                for (index, link) in entries.into_iter().enumerate() {
                    let mut add = || {
                        let key = match source_key(link) {
                            Some(key) => key,
                            None if !bulk => link.to_owned(),
                            None => return "Invalid URL",
                        };
                        if !seen.insert(key.clone()) || known.contains(&key) {
                            return "Duplicate";
                        }
                        let Ok(mut source) = api.post(
                            "/download-sources", &json!({ "url": link }), Options::public(),
                        ) else { return "Could not fetch source" };
                        let id = id_of(&source);
                        if id.is_empty() || id == "null" { return "Invalid source"; }
                        if ids.contains(&id) { return "Duplicate"; }
                        let Some(map) = source.as_object_mut() else { return "Invalid source" };
                        map.insert("isRemote".into(), json!(true));
                        map.insert("createdAt".into(), json!(hydra_core::library_actions::now_iso()));
                        if db.put_in(keys::DOWNLOAD_SOURCES, &id, &source).is_err() {
                            return "Could not save source";
                        }
                        added += 1;
                        known.insert(key);
                        ids.insert(id);
                        if subscribed && api.post("/profile/download-sources",
                            &json!({ "urls": [link] }), Options::default()).is_err()
                        {
                            return "Added locally. Profile sync failed";
                        }
                        "Added"
                    };
                    let status = add();
                    results.push(if bulk {
                        format!("{}  ·  {status}", index + 1)
                    } else {
                        status.to_string()
                    });
                }
                (added, results)
            },
            move |(added, results), cx| {
                let _ = weak.update(cx, |page, cx| {
                    if let Some(a) = page.add_source.as_mut() {
                        a.busy = false;
                        if bulk {
                            a.results.push(format!("Added {added} of {} sources", results.len()));
                            a.results.extend(results);
                        } else if added == 1 {
                            a.anim.close();
                        } else {
                            a.error = Some(tr(if results.first().is_some_and(|s| s == "Duplicate") {
                                "settings.download_source_already_exists"
                            } else {
                                "settings.failed_add_download_source"
                            }));
                        }
                    }
                    page.refresh_sources(cx);
                });
            },
        );
        cx.notify();
    }

    pub(super) fn render_add_source(
        &mut self,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.add_source.as_ref().is_some_and(|a| a.anim.done(now)) {
            self.add_source = None;
        }
        let a = self.add_source.as_ref()?;
        if a.anim.running(now) {
            window.request_animation_frame();
        }
        let body = div()
            .w(px(568.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(a.bulk, |el| {
                el.child(div().w_full().h(px(128.)).overflow_hidden().p(px(10.))
                    .rounded(px(8.)).border_1().border_color(white(0.25))
                    .child(gpui_elements::editable_text::text_area("bulk-source-urls")
                        .state(a.field.downgrade()).accepts_input(!a.busy)
                        .placeholder("Paste source URLs here, one per line")
                        .placeholder_color(white(0.5)).size_full().line_height(px(21.))))
                    .when(!a.results.is_empty(), |el| el.child(
                        div().id("bulk-source-results").max_h(px(120.)).overflow_y_scroll()
                            .children(a.results.iter().map(|line| div().child(line.clone())))
                    ))
            })
            .when(!a.bulk, |el| {
                el.child(div().text_color(hex(theme::BODY)).child(tr("settings.download_source_url")))
                    .child(text_field("add-source-url", &a.field,
                        tr("settings.insert_valid_json_url"), FieldTheme::Primary))
            })
            .children(a.error.clone().map(|e| {
                div()
                    .text_size(px(theme::SMALL_SIZE))
                    .text_color(hex(theme::ERROR))
                    .child(e)
            }))
            .child(
                div()
                    .pt(px(16.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("add-source-cancel", ButtonTheme::Outline)
                            .disabled(a.busy)
                            .label(if a.results.is_empty() { tr("settings.cancel") } else { "Done".into() })
                            .on_click(cx.listener(|page: &mut SettingsPage, _, _, cx| {
                                page.close_add_source(cx)
                            })),
                    )
                    .child(
                        button("add-source-submit", ButtonTheme::Primary)
                            .disabled(a.busy)
                            .label(if a.busy {
                                tr("settings.adding")
                            } else if a.bulk {
                                "Add sources".into()
                            } else {
                                tr("settings.add_download_source")
                            })
                            .on_click(cx.listener(|page: &mut SettingsPage, _, _, cx| {
                                page.submit_add_source(cx)
                            })),
                    ),
            )
            .into_any_element();
        let weak = cx.entity().downgrade();
        Some(crate::overlay::window_layer(
            window,
            crate::overlay::priority::MODAL,
            modal_frame(
                "add-source",
                ModalSpec {
                    title: if a.bulk { "Bulk add sources".into() } else { tr("settings.add_download_source") },
                    description: Some(if a.bulk {
                        "Paste up to 100 direct JSON links, one per line. Hydra checks each link and skips duplicates.".into()
                    } else { tr("settings.add_download_source_description") }),
                    large: false,
                    no_padding: false,
                    count: None,
                },
                &a.anim,
                now,
                body,
                move |_, cx| {
                    let _ = weak.update(cx, |page, cx| page.close_add_source(cx));
                },
            ),
        ))
    }

    pub(super) fn sources_panel(
        &mut self,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.sources_syncing || self.sources_removing;
        let empty = self.sources_loaded && self.sources.is_empty();
        let i18n = app::i18n();
        let spin = (app::now_ms() % 1000) as f32 / 1000.0 * std::f32::consts::TAU;
        let any_pending = self.sources.iter().any(pending);
        if any_pending || busy {
            window.request_animation_frame();
        }
        let _ = now;
        let cards = self.sources.iter().enumerate().map(|(i, s)| {
            let text = |k: &str| {
                s.get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let status = match text("status").as_str() {
                "PENDING_MATCHING" => tr("settings.download_source_pending_matching"),
                "MATCHED" => tr("settings.download_source_matched"),
                "MATCHING" => tr("settings.download_source_matching"),
                "FAILED" => tr("settings.download_source_failed"),
                "DEAD" => tr("settings.download_source_dead"),
                _ => SharedString::default(),
            };
            let is_pending = pending(s);
            let count = s
                .get("downloadCount")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let count_label: SharedString = if is_pending {
                tr("settings.download_source_no_information")
            } else {
                let formatted = i18n.format_number(count);
                i18n.t_count(
                    "settings.download_count",
                    count,
                    &[("countFormatted", formatted.into())],
                )
                .into()
            };
            let fingerprint = text("fingerprint");
            let id = id_of(s);
            let opacity = if self.sources_syncing {
                theme::DISABLED_OPACITY
            } else if is_pending {
                0.6
            } else {
                1.0
            };
            div()
                .id(SharedString::from(format!("source-row-{id}")))
                .relative()
                .p(px(16.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme::border())
                .bg(hex(theme::DARK_BACKGROUND))
                // li.settings-download-sources__item
                .map(|d| {
                    crate::custom_theme::apply::surface(
                        d,
                        crate::custom_theme::slot::DOWNLOAD_SOURCE,
                        8.,
                    )
                })
                .map(|d| {
                    crate::custom_theme::apply::boxed(
                        d,
                        crate::custom_theme::slot::DOWNLOAD_SOURCE,
                        crate::custom_theme::apply::BoxProps::INNER,
                    )
                })
                // syncing .5, pending .6 (0.2s)
                .opacity(opacity)
                .transitions(|t| {
                    crate::custom_theme::apply::eased(
                        t.opacity(gpui::millis(200).with_easing(theme::ease)),
                        crate::custom_theme::slot::DOWNLOAD_SOURCE,
                    )
                })
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .pb(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(21.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(hex(theme::BODY))
                                .map(|d| {
                                    crate::custom_theme::apply::text(
                                        d,
                                        crate::custom_theme::slot::DOWNLOAD_SOURCE_TITLE,
                                    )
                                })
                                .child(text("name")),
                        )
                        .child(
                            div().flex().child(
                                div()
                                    .px(px(9.))
                                    .py(px(5.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(white(0.2))
                                    .bg(white(0.1))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .when(is_pending, |d| {
                                        d.child(
                                            svg()
                                                .path(icon("sync-12"))
                                                .size(px(12.))
                                                .text_color(hex(theme::MUTED))
                                                .with_transformation(Transformation::rotate(
                                                    radians(spin),
                                                )),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(theme::TINY_SIZE))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(hex(theme::MUTED))
                                            .child(status),
                                    ),
                            ),
                        )
                        .child(
                            div().flex().child(
                                div()
                                    .id(("source-count", i))
                                    .text_size(px(11.67))
                                    .text_color(hex(theme::MUTED))
                                    // button.settings-download-sources__navigate-button > small
                                    .map(|d| {
                                        use crate::custom_theme::{apply, slot};
                                        apply::text(
                                            apply::with_hover(
                                                apply::surface(
                                                    d,
                                                    slot::DOWNLOAD_SOURCE_NAVIGATE,
                                                    0.,
                                                ),
                                                slot::DOWNLOAD_SOURCE_NAVIGATE,
                                            ),
                                            slot::DOWNLOAD_SOURCE_NAVIGATE_LABEL,
                                        )
                                    })
                                    .when(!fingerprint.is_empty(), |d| {
                                        let fp = fingerprint.clone();
                                        d.underline().cursor_pointer().on_click(cx.listener(
                                            move |_, _, _, cx| {
                                                cx.emit(NavEvent::Navigate(format!(
                                                    "/catalogue?downloadSourceFingerprint={}",
                                                    crate::nav::encode(&fp)
                                                )))
                                            },
                                        ))
                                    })
                                    .child(count_label),
                            ),
                        ),
                )
                .child(super::field_labeled(
                    tr("settings.download_source_url"),
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(super::path_box(text("url")))
                        .child(
                            button(("source-remove", i), ButtonTheme::Outline)
                                .disabled(self.sources_removing)
                                .glyph("no-entry", 16.)
                                .label(tr("settings.remove_download_source"))
                                .on_click(cx.listener(move |page: &mut SettingsPage, _, _, cx| {
                                    page.remove_source(Some(id.clone()), cx)
                                })),
                        ),
                ))
                .into_any_element()
        });
        let cards: Vec<AnyElement> = cards.collect();
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(div().text_color(hex(theme::BODY)).child(tr("settings.download_sources_description")))
            .child(
                div()
                    .flex().flex_wrap()
                    .gap(px(8.))
                    .child(
                        button("sources-sync", ButtonTheme::Outline)
                            .disabled(empty || busy)
                            .glyph("sync", 16.)
                            .label(tr("settings.sync_download_sources"))
                            .on_click(cx.listener(|page: &mut SettingsPage, _, _, cx| {
                                page.sync_sources(true, cx)
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        button("sources-remove-all", ButtonTheme::Danger)
                            .disabled(empty || busy)
                            .glyph("trash-16", 16.)
                            .label(tr("settings.button_delete_all_sources"))
                            .on_click(cx.listener(|_page: &mut SettingsPage, _, _, cx| {
                                let weak = cx.entity().downgrade();
                                modal::confirm(
                                    Confirm::new(
                                        tr("settings.title_confirmation_delete_all_sources"),
                                        tr("settings.description_confirmation_delete_all_sources"),
                                        tr("settings.confirm_button_confirmation_delete_all_sources"),
                                        tr("settings.cancel_button_confirmation_delete_all_sources"),
                                        false,
                                        move |_, cx| {
                                            let _ = weak.update(cx, |page, cx| page.remove_source(None, cx));
                                        },
                                    ),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        button("sources-bulk-add", ButtonTheme::Outline)
                            .disabled(busy)
                            .label("Bulk add sources")
                            .on_click(cx.listener(|page: &mut SettingsPage, _, _, cx| {
                                page.open_add_source("", cx);
                                if let Some(a) = page.add_source.as_mut() {
                                    a.bulk = true;
                                }
                            })),
                    )
                    .child(
                        button("sources-add", ButtonTheme::Outline)
                            .disabled(busy)
                            .glyph("plus-circle", 16.)
                            .label(tr("settings.add_download_source"))
                            .on_click(cx.listener(|page: &mut SettingsPage, _, _, cx| {
                                page.open_add_source("", cx)
                            })),
                    ),
            )
            .children(cards)
            .into_any_element()
    }
}

#[cfg(test)]
mod bulk_tests {
    use super::*;
    #[test]
    fn source_batch_handles_pasted_lines_and_duplicates() {
        assert_eq!(batch_entries(" a \r\n \r\n b "), vec!["a", "b"]);
        assert_eq!(source_key("https://EXAMPLE.com:443/a.json#x"), source_key("https://example.com/a.json"));
        assert_ne!(source_key("https://example.com/a?x=1"), source_key("https://example.com/a?x=2"));
        for invalid in ["file:///test", "https://name:pw@example.org", "bad link", "ftp://example.org"] {
            assert!(source_key(invalid).is_none());
        }
    }
}
