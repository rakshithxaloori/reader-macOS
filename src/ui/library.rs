use super::controls::{self, ButtonKind};
use super::icons::Icon;
use super::*;
use crate::{
    backend::Command,
    domain::{Article, Origin, Query, ReadFilter, Shelf, Sort, date_label},
};
use egui::{Align2, FontId, RichText, Sense, Ui, vec2};
pub struct State<'a> {
    pub view: View,
    pub query: &'a Query,
    pub total: u32,
    pub library_total: u32,
    pub grouped: bool,
    pub logos: &'a std::collections::HashMap<String, egui::TextureHandle>,
    pub rows: &'a [Article],
    pub publications: &'a [crate::domain::Publication],
    pub selected: Option<&'a ArticleId>,
    pub selection: &'a [ArticleId],
    pub selecting: bool,
    pub selecting_delete: bool,
    pub loading: bool,
    pub has_more: bool,
    pub scroll: f32,
}
pub fn draw(ui: &mut Ui, state: State<'_>, actions: &mut Vec<Action>) -> f32 {
    let colors = crate::theme::palette(ui.ctx());
    let mut q = state.query.clone();
    let before = q.clone();
    egui::Frame::new()
        .fill(colors.article)
        .inner_margin(egui::Margin {
            left: 16,
            right: 16,
            top: TITLEBAR_INSET as i8 + 6,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(state.view.label())
                        .font(FontId::new(24., egui::FontFamily::Name("Georgia".into())))
                        .color(colors.ink),
                );
                let up_next = state.view == View::UpNext;
                ui.label(
                    RichText::new(if up_next {
                        format!("{} of {}", state.total, Shelf::UP_NEXT_LIMIT)
                    } else {
                        state.total.to_string()
                    })
                    .size(12.)
                    .color(colors.muted),
                )
                .on_hover_text(format!(
                    "{} {}",
                    state.total,
                    if state.total == 1 {
                        "article"
                    } else {
                        "articles"
                    }
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let more = controls::icon_button(ui, Icon::More, "Library actions", false);
                    if controls::icon_button(
                        ui,
                        Icon::Shuffle,
                        "Serendipity: open a random unread article from the Archive or Library",
                        false,
                    )
                    .clicked()
                    {
                        actions.push(Action::Command(Command::Serendipity));
                    }
                    egui::Popup::menu(&more)
                        .align(egui::emath::RectAlign::BOTTOM_END)
                        .align_alternatives(&[])
                        .show(|ui| {
                            controls::menu_style(ui);
                            if controls::menu_item(ui, "Choose articles for a magazine", false)
                                .clicked()
                            {
                                actions.push(Action::SelectMagazine);
                                ui.close();
                            }
                            if controls::menu_item(ui, "Select articles to delete", false).clicked()
                            {
                                actions.push(Action::SelectDelete);
                                ui.close();
                            }
                            if controls::menu_item(ui, "Re-fetch all articles", false).clicked() {
                                actions.push(Action::Command(Command::RefetchAll));
                                ui.close();
                            }
                            let narrowed = state.grouped && !q.publication.is_empty();
                            if (narrowed || !q.feed.is_empty())
                                && q.scope == crate::domain::Scope::Inbox
                            {
                                ui.separator();
                                if controls::menu_item(
                                    ui,
                                    if q.feed.is_empty() {
                                        "Archive all articles in this publication"
                                    } else {
                                        "Archive all articles in this feed"
                                    },
                                    false,
                                )
                                .clicked()
                                {
                                    actions
                                        .push(Action::Command(Command::ArchiveMatching(q.clone())));
                                    ui.close();
                                }
                            }
                            if narrowed {
                                if q.scope != crate::domain::Scope::Inbox {
                                    ui.separator();
                                }
                                if controls::menu_item(ui, "Delete matching articles…", true)
                                    .clicked()
                                {
                                    actions.push(Action::ConfirmDeleteMatching {
                                        query: q.clone(),
                                        expected: state.total,
                                    });
                                    ui.close();
                                }
                            }
                        });
                    let unread = q.read == ReadFilter::Unread;
                    // Feeds and some scopes list every article regardless of read state.
                    if q.feed.is_empty()
                        && !q.scope.ignores_read()
                        && let Some(choice) =
                            controls::segmented(ui, &["Unread", "Read"], usize::from(!unread))
                    {
                        q.read = if choice == 0 {
                            ReadFilter::Unread
                        } else {
                            ReadFilter::Read
                        };
                    }
                });
            });
            ui.add_space(10.);
            let search = ui
                .horizontal(|ui| {
                    let search_width = (ui.available_width() - 38.).max(80.);
                    let search = ui
                        .allocate_ui(vec2(search_width, 34.), |ui| {
                            egui::Frame::new()
                                .fill(colors.reader)
                                .stroke(egui::Stroke::new(1., colors.divider))
                                .corner_radius(8)
                                .inner_margin(egui::Margin::symmetric(10, 3))
                                .show(ui, |ui| {
                                    ui.set_width(search_width - 22.);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 7.;
                                        let (icon, _) =
                                            ui.allocate_exact_size(vec2(16., 24.), Sense::hover());
                                        icons::draw(
                                            ui,
                                            egui::Rect::from_center_size(
                                                icon.center(),
                                                vec2(15., 15.),
                                            ),
                                            Icon::Search,
                                            colors.muted,
                                        );
                                        let clear_width =
                                            if q.search.is_empty() { 0. } else { 37. };
                                        let edit = ui.add_sized(
                                            [(ui.available_width() - clear_width).max(20.), 24.],
                                            egui::TextEdit::singleline(&mut q.search)
                                                .id(egui::Id::new("library-search"))
                                                .hint_text("Search")
                                                .frame(egui::Frame::NONE)
                                                .margin(vec2(0., 5.)),
                                        );
                                        if !q.search.is_empty()
                                            && controls::icon_button(
                                                ui,
                                                Icon::Close,
                                                "Clear search",
                                                false,
                                            )
                                            .clicked()
                                        {
                                            q.search.clear();
                                            edit.request_focus();
                                        }
                                        edit
                                    })
                                    .inner
                                })
                        })
                        .inner;
                    let customized = q.origin != Origin::All || state.grouped;
                    let filter =
                        controls::icon_button(ui, Icon::Filter, "Filter and sort", customized);
                    egui::Popup::menu(&filter)
                        .align(egui::emath::RectAlign::BOTTOM_END)
                        .align_alternatives(&[])
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(210.);
                            ui.spacing_mut().interact_size.y = 22.;
                            ui.spacing_mut().item_spacing.y = 2.;
                            ui.spacing_mut().button_padding = vec2(8., 4.);
                            let heading = |ui: &mut Ui, text: &str| {
                                ui.label(RichText::new(text).size(10.).color(colors.muted));
                            };
                            heading(ui, "SHOW");
                            for (origin, label) in [
                                (Origin::All, "All articles"),
                                (Origin::Saved, "Deliberately saved"),
                                (Origin::Rss, "Discovered by RSS"),
                            ] {
                                if ui.selectable_label(q.origin == origin, label).clicked() {
                                    q.origin = origin;
                                }
                            }
                            ui.separator();
                            heading(ui, "SORT BY");
                            for sort in Sort::ALL {
                                let label = if q.sort == sort {
                                    format!(
                                        "{}  {}",
                                        sort.label(),
                                        if q.ascending { "↑" } else { "↓" }
                                    )
                                } else {
                                    sort.label().to_owned()
                                };
                                if ui
                                    .selectable_label(q.sort == sort, label)
                                    .on_hover_text("Choose the current sort again to reverse it")
                                    .clicked()
                                {
                                    q.sort_by(sort);
                                }
                            }
                            ui.separator();
                            if ui
                                .selectable_label(state.grouped, "Group by publication")
                                .clicked()
                            {
                                actions.push(Action::Group(!state.grouped));
                            }
                        });
                    search
                })
                .inner;
            if search.inner.has_focus() {
                ui.painter().rect_stroke(
                    search.response.rect,
                    8.,
                    egui::Stroke::new(1.5, colors.green),
                    egui::StrokeKind::Outside,
                );
            }
            // Feed and publication drill-ins share one back row: arrow plus the
            // name in row-title weight.
            let drill = if !q.feed.is_empty() {
                Some((q.feed_title.clone(), "Back to feeds"))
            } else if state.grouped && !q.publication.is_empty() {
                Some((
                    state
                        .publications
                        .iter()
                        .find(|p| p.host == q.publication)
                        .map_or(q.publication.clone(), |p| p.name.clone()),
                    "All publications",
                ))
            } else {
                None
            };
            if let Some((name, back_label)) = drill {
                ui.add_space(2.);
                let back = ui
                    .horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        let back = controls::icon_button(ui, Icon::ArrowLeft, back_label, false);
                        ui.add(
                            egui::Label::new(
                                RichText::new(name)
                                    .font(FontId::new(
                                        15.,
                                        egui::FontFamily::Name("System Semibold".into()),
                                    ))
                                    .color(colors.ink),
                            )
                            .truncate(),
                        );
                        back
                    })
                    .inner;
                if back.clicked() {
                    if q.feed.is_empty() {
                        q.publication.clear();
                    } else {
                        actions.push(Action::Navigate(View::Feeds));
                    }
                }
            }
            if state.selecting {
                ui.add_space(8.);
                egui::Frame::new()
                    .fill(colors.reader)
                    .stroke(egui::Stroke::new(1., colors.divider))
                    .corner_radius(10)
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 4.;
                        ui.label(
                            RichText::new(if state.selecting_delete {
                                "Choose articles to delete"
                            } else {
                                "Choose articles for your magazine"
                            })
                            .font(FontId::new(
                                13.,
                                egui::FontFamily::Name("System Semibold".into()),
                            ))
                            .color(colors.ink),
                        );
                        ui.label(
                            RichText::new(if state.selecting_delete {
                                "Click articles to select them."
                            } else {
                                "Click articles in the order you want to read them."
                            })
                            .size(11.5)
                            .color(colors.muted),
                        );
                        ui.add_space(4.);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{} selected", state.selection.len()))
                                    .size(11.5)
                                    .color(colors.muted),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add_enabled_ui(!state.selection.is_empty(), |ui| {
                                        if controls::action(
                                            ui,
                                            if state.selecting_delete {
                                                "Delete selected"
                                            } else {
                                                "Create draft"
                                            },
                                            if state.selecting_delete {
                                                ButtonKind::Danger
                                            } else {
                                                ButtonKind::Primary
                                            },
                                        )
                                        .clicked()
                                        {
                                            actions.push(if state.selecting_delete {
                                                Action::ConfirmDelete(state.selection.to_vec())
                                            } else {
                                                Action::DraftDialog
                                            });
                                        }
                                    });
                                    if controls::action(ui, "Cancel", ButtonKind::Secondary)
                                        .clicked()
                                    {
                                        actions.push(Action::CancelSelection);
                                    }
                                },
                            );
                        });
                    });
            }
        });
    if q != before {
        actions.push(Action::Query(q));
    }
    let scroll = egui::ScrollArea::vertical()
        .id_salt(format!("list-{:?}", state.view))
        .vertical_scroll_offset(state.scroll)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            // Selection needs article checkboxes, so it lists articles flat.
            if state.grouped
                && !state.selecting
                && state.query.publication.is_empty()
                && state.query.feed.is_empty()
                && !state.publications.is_empty()
            {
                ui.add_space(6.);
                let archivable = state.query.scope == crate::domain::Scope::Inbox;
                for publication in state.publications {
                    let (host, count) = (&publication.host, &publication.count);
                    // Same geometry as an article row so grouped and flat lists align.
                    let (rect, response) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 86.), Sense::click());
                    let menu_rect = egui::Rect::from_center_size(
                        egui::pos2(rect.right() - 30., rect.center().y),
                        vec2(28., 28.),
                    );
                    let hovered = ui.rect_contains_pointer(rect);
                    let painter = ui.painter().with_clip_rect(rect);
                    painter.rect_filled(
                        rect,
                        0.,
                        if hovered {
                            colors.hover
                        } else {
                            colors.article
                        },
                    );
                    painter.line_segment(
                        [rect.left_bottom(), rect.right_bottom()],
                        egui::Stroke::new(1., colors.divider),
                    );
                    let tile = egui::Rect::from_min_size(rect.min + vec2(16., 25.), vec2(36., 36.));
                    painter.rect_filled(tile, 5., colors.selected);
                    if let Some(image) = state.logos.get(&format!("publication-icon:{host}")) {
                        painter.image(
                            image.id(),
                            tile.shrink(2.),
                            egui::Rect::from_min_max(egui::pos2(0., 0.), egui::pos2(1., 1.)),
                            egui::Color32::WHITE,
                        );
                    } else {
                        let initial = publication
                            .name
                            .chars()
                            .find(|c| c.is_alphanumeric())
                            .unwrap_or('·')
                            .to_uppercase()
                            .to_string();
                        painter.text(
                            tile.center(),
                            Align2::CENTER_CENTER,
                            initial,
                            FontId::new(20., egui::FontFamily::Name("Georgia".into())),
                            colors.green,
                        );
                    }
                    let text_x = rect.left() + 62.;
                    let text_width = (menu_rect.left() - 8. - text_x).max(20.);
                    let mut title = egui::text::LayoutJob::simple(
                        publication.name.clone(),
                        FontId::new(14., egui::FontFamily::Name("System Semibold".into())),
                        colors.ink,
                        text_width,
                    );
                    title.wrap.max_rows = 1;
                    title.wrap.break_anywhere = true;
                    let title = ui.fonts_mut(|f| f.layout_job(title));
                    painter.galley(
                        egui::pos2(text_x, rect.center().y - title.size().y - 1.),
                        title,
                        colors.ink,
                    );
                    let articles = if *count == 1 {
                        "1 article".to_owned()
                    } else {
                        format!("{count} articles")
                    };
                    let mut detail = egui::text::LayoutJob::simple(
                        if publication.name == *host {
                            articles
                        } else {
                            format!("{host} · {articles}")
                        },
                        FontId::proportional(11.),
                        colors.muted,
                        text_width,
                    );
                    detail.wrap.max_rows = 1;
                    detail.wrap.break_anywhere = true;
                    let detail = ui.fonts_mut(|f| f.layout_job(detail));
                    painter.galley(
                        egui::pos2(text_x, rect.center().y + 3.),
                        detail,
                        colors.muted,
                    );
                    let menu_id = ui.id().with(("publication-menu", host));
                    let menu_open = egui::Popup::is_id_open(ui.ctx(), menu_id);
                    if hovered || menu_open {
                        {
                            // A child UI, not a scope: a scope would allocate the
                            // menu rect in the list and pull the next row up.
                            let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(menu_rect));
                            let more = controls::icon_button(
                                ui,
                                Icon::More,
                                &format!("Actions for {host}"),
                                false,
                            );
                            egui::Popup::menu(&more)
                                .id(menu_id)
                                .align(egui::emath::RectAlign::BOTTOM_END)
                                .align_alternatives(&[])
                                .show(|ui| {
                                    controls::menu_style(ui);
                                    let mut q = state.query.clone();
                                    q.publication = host.clone();
                                    if archivable
                                        && controls::menu_item(
                                            ui,
                                            "Archive all articles in this publication",
                                            false,
                                        )
                                        .clicked()
                                    {
                                        actions.push(Action::Command(Command::ArchiveMatching(
                                            q.clone(),
                                        )));
                                        ui.close();
                                    }
                                    if archivable {
                                        ui.separator();
                                    }
                                    if controls::menu_item(
                                        ui,
                                        "Delete all articles in this publication…",
                                        true,
                                    )
                                    .clicked()
                                    {
                                        actions.push(Action::ConfirmDeleteMatching {
                                            query: q,
                                            expected: *count,
                                        });
                                        ui.close();
                                    }
                                });
                        }
                    } else {
                        icons::draw(
                            ui,
                            egui::Rect::from_center_size(menu_rect.center(), vec2(14., 14.)),
                            Icon::ChevronRight,
                            colors.muted,
                        );
                    }
                    if response.clicked()
                        && !ui
                            .ctx()
                            .pointer_interact_pos()
                            .is_some_and(|p| menu_rect.contains(p))
                    {
                        let mut q = state.query.clone();
                        q.publication = host.clone();
                        actions.push(Action::Query(q));
                    }
                    controls::focus(ui, &response);
                }
                return;
            }
            for article in state.rows {
                let (rect, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 86.), Sense::click());
                let selected = state.selected == Some(&article.id);
                let checked = state.selection.contains(&article.id);
                response.widget_info(|| {
                    let label = format!(
                        "{}, {}",
                        article.title,
                        if article.read_at.is_some() {
                            "Read"
                        } else {
                            "Unread"
                        }
                    );
                    if state.selecting {
                        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, checked, label)
                    } else {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
                    }
                });
                let painter = ui.painter().with_clip_rect(rect);
                painter.rect_filled(
                    rect,
                    0.,
                    if selected || checked {
                        colors.selected
                    } else if response.hovered() {
                        colors.hover
                    } else {
                        colors.article
                    },
                );
                painter.line_segment(
                    [rect.left_bottom(), rect.right_bottom()],
                    egui::Stroke::new(1., colors.divider),
                );
                if selected {
                    painter.rect_filled(
                        egui::Rect::from_min_size(rect.min, vec2(3., 86.)),
                        0.,
                        colors.green,
                    );
                }
                let icon = egui::Rect::from_min_size(rect.min + vec2(16., 25.), vec2(36., 36.));
                painter.rect_filled(icon, 5., colors.selected);
                if !state.selecting
                    && article
                        .logo_url
                        .as_ref()
                        .and_then(|url| state.logos.get(url))
                        .is_some()
                {
                    let image = state
                        .logos
                        .get(article.logo_url.as_ref().expect("Known logo"))
                        .expect("Cached logo");
                    painter.image(
                        image.id(),
                        icon.shrink(2.),
                        egui::Rect::from_min_max(egui::pos2(0., 0.), egui::pos2(1., 1.)),
                        egui::Color32::WHITE,
                    );
                } else if state.selecting {
                    icons::draw(
                        ui,
                        egui::Rect::from_center_size(
                            icon.center()
                                - vec2(
                                    0.,
                                    if checked && !state.selecting_delete {
                                        5.
                                    } else {
                                        0.
                                    },
                                ),
                            vec2(20., 20.),
                        ),
                        if checked {
                            Icon::CheckSquare
                        } else {
                            Icon::Square
                        },
                        colors.green,
                    );
                    if checked && !state.selecting_delete {
                        let order = state
                            .selection
                            .iter()
                            .position(|id| id == &article.id)
                            .expect("Selected article has an order")
                            + 1;
                        painter.text(
                            icon.center() + vec2(0., 10.),
                            Align2::CENTER_CENTER,
                            order.to_string(),
                            FontId::proportional(10.),
                            colors.green,
                        );
                    }
                } else {
                    painter.text(
                        icon.center(),
                        Align2::CENTER_CENTER,
                        article
                            .site
                            .chars()
                            .next()
                            .unwrap_or('A')
                            .to_uppercase()
                            .to_string(),
                        FontId::new(20., egui::FontFamily::Name("Georgia".into())),
                        colors.green,
                    );
                }
                // Fade read text in lists filtered by read state. Icons, selection
                // and hit targets stay unchanged.
                let mut text_painter = painter.clone();
                if !state.query.scope.ignores_read() && article.read_at.is_some() {
                    text_painter.set_opacity(0.72);
                }
                let x = rect.left() + 62.;
                let width = rect.width() - 78.;
                let title = egui::text::LayoutJob::simple(
                    article.title.clone(),
                    FontId::new(14., egui::FontFamily::Name("System Semibold".into())),
                    colors.ink,
                    width,
                );
                let mut title = title;
                title.wrap.max_rows = 1;
                title.wrap.break_anywhere = true;
                let galley = ui.fonts_mut(|f| f.layout_job(title));
                text_painter.galley(egui::pos2(x, rect.top() + 9.), galley, colors.ink);
                let mut excerpt = egui::text::LayoutJob::simple(
                    article.excerpt.clone(),
                    FontId::proportional(12.),
                    colors.muted,
                    width,
                );
                excerpt.wrap.max_rows = 2;
                let galley = ui.fonts_mut(|f| f.layout_job(excerpt));
                text_painter.galley(egui::pos2(x, rect.top() + 28.), galley, colors.muted);
                let mut host = if article.site.trim().is_empty() {
                    url::Url::parse(&article.url)
                        .ok()
                        .and_then(|u| {
                            u.host_str()
                                .map(|h| h.trim_start_matches("www.").to_owned())
                        })
                        .unwrap_or_default()
                } else {
                    article.site.trim_start_matches("www.").to_owned()
                };
                if article.word_count > 0 {
                    host.push_str(&format!(" · {} min", article.minutes()));
                }
                // Copy quality is stated in words, not a warning glyph. Partial copies
                // are still readable, so the reader explains them when opened.
                match article.status {
                    CopyStatus::Failed => host.push_str(" · Unavailable"),
                    CopyStatus::Pending => host.push_str(" · Fetching"),
                    CopyStatus::Partial | CopyStatus::Saved => {}
                }
                let date = date_label(&article.saved_at);
                let date_galley = ui
                    .fonts_mut(|f| f.layout_no_wrap(date, FontId::proportional(10.), colors.muted));
                let host_width = (width - date_galley.size().x - 12.).max(0.);
                let mut host_job = egui::text::LayoutJob::simple(
                    host,
                    FontId::proportional(10.),
                    colors.muted,
                    host_width,
                );
                host_job.wrap.max_rows = 1;
                host_job.wrap.break_anywhere = true;
                let host_galley = ui.fonts_mut(|f| f.layout_job(host_job));
                text_painter.galley(
                    egui::pos2(x, rect.bottom() - 8. - host_galley.size().y),
                    host_galley,
                    colors.muted,
                );
                text_painter.galley(
                    egui::pos2(
                        rect.right() - 16. - date_galley.size().x,
                        rect.bottom() - 8. - date_galley.size().y,
                    ),
                    date_galley,
                    colors.muted,
                );
                // Unread marker in views that mix read states: the conventional
                // left-margin dot, level with the title.
                if state.query.scope.ignores_read() && article.read_at.is_none() {
                    painter.circle_filled(
                        egui::pos2(rect.left() + 8., rect.top() + 18.),
                        3.,
                        colors.green,
                    );
                }
                controls::focus(ui, &response);
                if response.clicked() {
                    actions.push(if state.selecting {
                        Action::ToggleSelection(article.id.clone())
                    } else {
                        Action::Open(article.id.clone())
                    });
                }
            }
            if state.loading {
                ui.add_space(16.);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Loading articles…")
                            .size(12.)
                            .color(colors.muted),
                    );
                });
            } else if state.has_more {
                ui.add_space(8.);
                let r = controls::action(ui, "Load more articles", ButtonKind::Quiet);
                if r.clicked() || ui.is_rect_visible(r.rect) {
                    actions.push(Action::LoadMore);
                }
            } else if state.rows.is_empty() {
                let empty_library = state.library_total == 0;
                let filtered = !state.query.search.is_empty()
                    || !state.query.publication.is_empty()
                    || state.query.origin != Origin::All;
                let unread = state.query.read == ReadFilter::Unread;
                let all_states = state.query.scope.ignores_read();
                let (title, description) = if empty_library {
                    (
                        "Your reading list starts here",
                        "Save an article to begin building your reading list.",
                    )
                } else if filtered {
                    (
                        "No matching articles",
                        "Try a different search or clear your filters.",
                    )
                } else if let Some(empty) = shelf_empty(state.view, unread) {
                    empty
                } else if unread {
                    (
                        "You're all caught up",
                        "Switch to Read to revisit articles you've finished.",
                    )
                } else {
                    (
                        "No read articles here",
                        "Switch to Unread to find your next article.",
                    )
                };
                controls::empty(
                    ui,
                    match state.view {
                        View::Archive => Icon::Archive,
                        View::Favorites => Icon::Star,
                        View::UpNext => Icon::shelf(Shelf::UpNext),
                        View::QuickHits => Icon::shelf(Shelf::QuickHits),
                        View::DeepDives => Icon::shelf(Shelf::DeepDives),
                        View::Library => Icon::shelf(Shelf::Library),
                        _ => Icon::Inbox,
                    },
                    title,
                    description,
                );
                egui::Frame::new().inner_margin(16).show(ui, |ui| {
                    if empty_library {
                        if controls::action(ui, "Save a link", ButtonKind::Primary).clicked() {
                            actions.push(Action::SaveDialog);
                        }
                    } else if filtered {
                        if controls::action(ui, "Clear filters", ButtonKind::Secondary).clicked() {
                            let mut query = state.query.clone();
                            query.search.clear();
                            query.publication.clear();
                            query.origin = Origin::All;
                            actions.push(Action::Query(query));
                        }
                    } else if !all_states
                        && controls::action(
                            ui,
                            if unread {
                                "Show read articles"
                            } else {
                                "Show unread articles"
                            },
                            ButtonKind::Secondary,
                        )
                        .clicked()
                    {
                        let mut query = state.query.clone();
                        query.read = if unread {
                            ReadFilter::Read
                        } else {
                            ReadFilter::Unread
                        };
                        actions.push(Action::Query(query));
                    }
                });
            }
        });
    scroll.state.offset.y
}

/// What an empty view says when nothing filters it. Scopes that list every
/// read state always have one; Quick Hits and Deep Dives only when unread.
fn shelf_empty(view: View, unread: bool) -> Option<(&'static str, &'static str)> {
    Some(match view {
        View::Favorites => (
            "No favorites yet",
            "Star an article in the reader to keep it here.",
        ),
        View::Archive => (
            "Nothing archived yet",
            "Archived articles keep their read state and wait here.",
        ),
        View::UpNext => (
            "Up Next is empty",
            "Choose up to 7 articles to read next from the shelf menu in the reader.",
        ),
        View::Library => (
            "Your Library is empty",
            "Keep reference articles here to search when a topic comes up. Nothing here is a to-do.",
        ),
        View::QuickHits if unread => (
            "No quick hits waiting",
            "Articles up to 2,500 words land here when they are saved.",
        ),
        View::DeepDives if unread => (
            "No deep dives waiting",
            "Articles over 2,500 words and PDFs of 5 or more pages land here.",
        ),
        _ => return None,
    })
}
