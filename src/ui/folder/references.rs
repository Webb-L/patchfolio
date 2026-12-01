use super::*;
use crate::ui::context_menu::{attach, copy_item, target_item};
use gpui_kit::base::{Toolbar, ToolbarGroup};
use gpui_kit::component::{Disableable, Selectable, input::Input, scroll::ScrollableElement};
use std::collections::BTreeMap;

pub(super) const CATEGORIES: [(&str, &str); 3] = [
    ("folder_local", "refs/heads/"),
    ("folder_remote", "refs/remotes/"),
    ("folder_tags", "refs/tags/"),
];

pub(super) enum RefRow {
    Group {
        key: String,
        label: String,
        depth: usize,
        open: bool,
        category: Option<usize>,
    },
    Choice {
        name: Option<OsString>,
        label: String,
        owners: Vec<usize>,
        depth: usize,
    },
}

impl FolderView {
    fn choose_history_reference(
        &mut self,
        name: Option<OsString>,
        additive: bool,
        cx: &mut Context<Self>,
    ) {
        if !additive || name.is_none() {
            self.filter.refs.clear();
        }
        if let Some(name) = name {
            if let Some(pos) = self.filter.refs.iter().position(|r| r == &name) {
                self.filter.refs.remove(pos);
            } else {
                self.filter.refs.push(name);
            }
        }
        self.reset_history(cx);
    }

    pub(super) fn rebuild_refs(&mut self, cx: &App) {
        let needle = self.ref_search.read(cx).value().to_lowercase();
        let mut refs: BTreeMap<&std::ffi::OsStr, Vec<usize>> = BTreeMap::new();
        for (i, m) in self
            .members
            .iter()
            .enumerate()
            .filter(|(i, m)| m.present && self.scope.is_none_or(|owner| owner == *i))
        {
            for r in &m.log.refs {
                refs.entry(&r.name).or_default().push(i);
            }
        }
        let mut rows = vec![RefRow::Choice {
            name: None,
            label: message("folder_all").to_string(),
            owners: Vec::new(),
            depth: 0,
        }];
        if let Some(owners) = refs.get(std::ffi::OsStr::new("HEAD"))
            && "head".contains(&needle)
        {
            rows.push(RefRow::Choice {
                name: Some("HEAD".into()),
                label: "HEAD".into(),
                owners: owners.clone(),
                depth: 0,
            });
        }
        for (category, (key, prefix)) in CATEGORIES.into_iter().enumerate() {
            let mut matches: Vec<_> = refs
                .iter()
                .filter_map(|(&name, owners)| {
                    let text = name.to_string_lossy();
                    let short = text.strip_prefix(prefix)?;
                    short
                        .to_lowercase()
                        .contains(&needle)
                        .then(|| (name, short.to_owned(), owners))
                })
                .collect();
            if matches.is_empty() {
                continue;
            }
            let is_open = |key: &str| {
                !needle.is_empty()
                    || (self.ref_groups_open_by_default[category]
                        != self.toggled_ref_groups.contains(key))
            };
            let open = is_open(key);
            rows.push(RefRow::Group {
                key: key.into(),
                label: message(key).into(),
                depth: 0,
                open,
                category: Some(category),
            });
            if !open {
                continue;
            }
            let mut last = String::new();
            for (name, short, owners) in matches.drain(..) {
                let (label, depth) = if let Some((dir, leaf)) = short.rsplit_once('/') {
                    let group = format!("{prefix}{dir}");
                    let open = is_open(&group);
                    if last != group {
                        rows.push(RefRow::Group {
                            key: group.clone(),
                            label: dir.into(),
                            depth: 1,
                            open,
                            category: None,
                        });
                        last = group;
                    }
                    if !open {
                        continue;
                    }
                    (leaf.to_owned(), 2)
                } else {
                    (short, 1)
                };
                rows.push(RefRow::Choice {
                    name: Some(name.to_owned()),
                    label,
                    owners: owners.clone(),
                    depth,
                });
            }
        }
        self.ref_rows = rows;
    }

    fn ref_group_actions(&self, category: Option<usize>, cx: &Context<Self>) -> ToolbarGroup {
        let can_toggle = self.ref_search.read(cx).value().is_empty()
            && (category.is_some()
                || self
                    .ref_rows
                    .iter()
                    .any(|row| matches!(row, RefRow::Group { .. })));
        let mut actions = ToolbarGroup::new((
            "reference-group-actions",
            category.unwrap_or(CATEGORIES.len()),
        ))
        .label(message(
            category.map_or("history_refs", |index| CATEGORIES[index].0),
        ))
        .flex_none()
        .gap_1();
        for (key, icon, open) in [
            (
                "tree_expand_all",
                assets::IconName::ListChevronsUpDown,
                true,
            ),
            (
                "tree_collapse_all",
                assets::IconName::ListChevronsDownUp,
                false,
            ),
        ] {
            let label = match category {
                Some(category) => format!("{} · {}", message(CATEGORIES[category].0), message(key)),
                None => message(key).to_string(),
            };
            actions = actions.child(
                Button::new((key, category.unwrap_or(CATEGORIES.len())))
                    .ghost()
                    .small()
                    .icon(icon)
                    .disabled(!can_toggle)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(category) = category {
                            let (key, prefix) = CATEGORIES[category];
                            this.ref_groups_open_by_default[category] = open;
                            this.toggled_ref_groups
                                .retain(|group| group != key && !group.starts_with(prefix));
                        } else {
                            this.ref_groups_open_by_default.fill(open);
                            this.toggled_ref_groups.clear();
                        }
                        this.rebuild_refs(cx);
                        cx.notify();
                    })),
            );
        }
        actions
    }

    pub(super) fn refs_panel(&self, cx: &Context<Self>) -> Div {
        let list = uniform_list(
            "folder-ref-list",
            self.ref_rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|i| match this.ref_rows.get(i)? {
                        RefRow::Group {
                            key,
                            label,
                            depth,
                            open,
                            category,
                        } => {
                            let key = key.clone();
                            let toggle = Button::new(("ref-group", i))
                                .ghost()
                                .small()
                                .w_full()
                                .accessibility_label(label.clone())
                                .aria_expanded(*open)
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .pl(px(*depth as f32 * 11.))
                                        .child(
                                            Icon::new(if *open {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .xsmall(),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(label.clone()),
                                        ),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.toggled_ref_groups.remove(&key) {
                                        this.toggled_ref_groups.insert(key.clone());
                                    }
                                    this.rebuild_refs(cx);
                                    cx.notify();
                                }));
                            Some(if let Some(category) = category {
                                div()
                                    .flex()
                                    .items_center()
                                    .w_full()
                                    .child(div().flex_1().min_w_0().child(toggle))
                                    .child(this.ref_group_actions(Some(*category), cx))
                                    .into_any_element()
                            } else {
                                toggle.into_any_element()
                            })
                        }
                        RefRow::Choice {
                            name,
                            label,
                            owners,
                            depth,
                        } => {
                            let owner_names = owners
                                .iter()
                                .map(|&owner| this.members[owner].name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            let title = if name.is_none() {
                                label.clone()
                            } else {
                                format!(
                                    "{} · {owner_names}",
                                    name.as_deref().unwrap_or_default().to_string_lossy()
                                )
                            };
                            let selected = name.as_ref().map_or_else(
                                || this.filter.refs.is_empty(),
                                |name| this.filter.refs.contains(name),
                            );
                            let marker = if name.is_none() {
                                Icon::new(IconName::GalleryVerticalEnd)
                                    .xsmall()
                                    .into_any_element()
                            } else {
                                const VISIBLE_COLORS: usize = 5;
                                let mut seen = HashSet::new();
                                let markers = owners
                                    .iter()
                                    .copied()
                                    .filter(|&owner| seen.insert(this.repository_color(owner)))
                                    .collect::<Vec<_>>();
                                let remaining = markers.len().saturating_sub(VISIBLE_COLORS);
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(px(2.))
                                    .children(
                                        markers
                                            .into_iter()
                                            .take(VISIBLE_COLORS)
                                            .map(|owner| this.dot(owner)),
                                    )
                                    .when(remaining > 0, |group| {
                                        group.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!("+{remaining}")),
                                        )
                                    })
                                    .into_any_element()
                            };
                            let chosen = name.clone();
                            let button = Button::new(("ref-item", i))
                                    .small()
                                    .ghost()
                                    .w_full()
                                    .selected(selected)
                                    .toggled(selected)
                                    .accessibility_label(title.clone())
                                    .tooltip(title)
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1()
                                            .pl(px(*depth as f32 * 11.))
                                            .child(marker)
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .max_w(px(85.))
                                                    .truncate()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(owner_names),
                                            ),
                                    )
                                    .on_click(cx.listener(
                                        move |this, event: &ClickEvent, _, cx| {
                                            let additive = event.modifiers().control
                                                || event.modifiers().platform
                                                || event.modifiers().shift;
                                            this.choose_history_reference(chosen.clone(), additive, cx);
                                        },
                                    ));
                            let Some(name) = name.clone() else {
                                return Some(button.into_any_element());
                            };
                            let view = cx.entity().downgrade();
                            Some(attach(button, move |menu, _, _| {
                                let target = name.clone();
                                menu
                                    .item(target_item(message("history_refs"), true, view.clone(), move |this, _, cx| {
                                        if !this.ref_rows.iter().any(|row| matches!(row,
                                            RefRow::Choice { name: Some(name), .. } if name == &target)) {
                                            return false;
                                        }
                                        this.choose_history_reference(Some(target.clone()), false, cx);
                                        true
                                    }))
                                    .item(copy_item(message("menu_copy_ref"), name.to_string_lossy().into_owned()))
                            }).into_any_element())
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.ref_scroll);
        div()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                Toolbar::new("reference-toolbar")
                    .aria_label(message("history_refs"))
                    .disabled(true)
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .p_2()
                    .child(
                        div().flex_1().min_w(px(120.)).child(
                            Input::new(&self.ref_search)
                                .prefix(Icon::new(IconName::Search).small())
                                .cleanable(true)
                                .aria_label(message("folder_find_ref")),
                        ),
                    )
                    .child(self.ref_group_actions(None, cx)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.ref_scroll),
            )
    }
}
