//! Activity feed (`48:notifications`) sidebar and empty-pane presentation.
use crate::activity::{self, ActivityItem, ActivityKind};
use crate::i18n::tr;
use crate::*;
use iced::widget::{column, container, row, scrollable, space, stack, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Fill};

pub fn sidebar(state: &TeamsApp, width: iced::Length) -> Element<'static, AppMessage> {
    let shared_header = matches!(width, iced::Length::Fixed(_));
    let fixed_width = match width {
        iced::Length::Fixed(value) => Some(value),
        _ => None,
    };

    let more_button = hint(
        button(icon_tone(
            Icon::More,
            if state.activity_menu_open {
                Tone::Accent
            } else {
                Tone::Secondary
            },
            18.0,
        ))
        .padding(7)
        .on_press(AppMessage::ToggleActivityMenu)
        .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 4.0)),
        tr("More options"),
    );
    let search_button = hint(
        button(icon_tone(
            Icon::Search,
            if state.activity_filter.search_open {
                Tone::Accent
            } else {
                Tone::Secondary
            },
            18.0,
        ))
        .padding(7)
        .on_press(AppMessage::ToggleActivitySearch)
        .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 4.0)),
        tr("Filter activity"),
    );
    let header_row = row![
        text(tr("Activity"))
            .size(22)
            .font(semibold())
            .style(ui_text(Tone::Text)),
        space::horizontal(),
        more_button,
        search_button,
    ]
    .spacing(4)
    .align_y(Alignment::Center);

    let header = if shared_header {
        container(header_row)
            .padding([0, 20])
            .center_y(appearance::metrics::CHAT_HEADER)
    } else {
        container(header_row).padding([12, 16])
    };

    let filter_pill = |label: &'static str, selected: bool, action: AppMessage| {
        button(text(label).size(13))
            .padding([4, 11])
            .on_press(action)
            .style(appearance::ui_filter(selected))
    };
    let filters = row![
        filter_pill(
            tr("Unread"),
            state.activity_filter.unread_only,
            AppMessage::ToggleActivityFilterUnread,
        ),
        filter_pill(
            tr("@Mentions"),
            state.activity_filter.mentions_only,
            AppMessage::ToggleActivityFilterMentions,
        ),
        filter_pill(
            tr("Tag mentions"),
            state.activity_filter.tag_mentions_only,
            AppMessage::ToggleActivityFilterTagMentions,
        ),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .wrap();

    let mut top = column![header, divider()].spacing(0);

    if state.activity_menu_open {
        let can_mark_all = !state.activity_items.is_empty();
        let has_unread = activity::unread_count(&state.activity_items) > 0;
        let menu_bar = container(
            row![
                button(
                    row![
                        icon_tone(
                            Icon::Check,
                            if has_unread {
                                Tone::Accent
                            } else {
                                Tone::Secondary
                            },
                            14.0
                        ),
                        text(tr("Mark all as read")).size(12),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([6, 10])
                .on_press_maybe(can_mark_all.then_some(AppMessage::MarkAllActivityRead))
                .style(ui_button(Tone::Surface, Tone::Hover, Tone::Text, 6.0)),
                button(
                    row![
                        icon_tone(Icon::Refresh, Tone::Secondary, 14.0),
                        text(tr("Refresh")).size(12),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([6, 10])
                .on_press(AppMessage::RefreshActivityFeed)
                .style(ui_button(Tone::Surface, Tone::Hover, Tone::Text, 6.0)),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .wrap(),
        )
        .width(Fill)
        .padding([8, 14]);
        top = top.push(menu_bar);
    }

    if state.activity_filter.search_open {
        let search_box = container(
            row![
                text_input(tr("Filter activity…"), &state.activity_filter.search_query)
                    .on_input(AppMessage::ActivitySearchChanged)
                    .size(13)
                    .padding([6, 10])
                    .style(ui_input(true)),
                button(icon_tone(Icon::Dismiss, Tone::Secondary, 14.0))
                    .padding(6)
                    .on_press(AppMessage::ToggleActivitySearch)
                    .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 4.0)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([8, 14]);
        top = top.push(search_box);
    }

    top = top.push(container(filters).width(Fill).padding([10, 14]));

    let mut list = column![].spacing(2).padding([0, 8]);
    if let Some(error) = state.activity_error.as_deref() {
        list = list.push(
            container(
                column![
                    text(error.to_owned())
                        .size(12)
                        .style(ui_text(Tone::Danger)),
                    button(text(tr("Try again")).size(12).font(semibold()))
                        .padding([5, 10])
                        .on_press(AppMessage::RefreshActivityFeed)
                        .style(ui_button(Tone::Surface, Tone::Hover, Tone::Accent, 4.0)),
                ]
                .spacing(8),
            )
            .width(Fill)
            .padding([10, 12]),
        );
    }

    let preview_chars = fixed_width
        .map(|w| ((w - 92.0).max(120.0) / 6.8) as usize)
        .unwrap_or(52)
        .clamp(24, 72);

    let mut visible_count = 0usize;
    for item in &state.activity_items {
        if !activity::matches_filter(item, &state.activity_filter) {
            continue;
        }
        visible_count += 1;
        list = list.push(activity_row(state, item, preview_chars));
    }

    if visible_count == 0 {
        let empty_text = if state.activity_loading {
            tr("Loading…")
        } else if state.activity_filter.unread_only
            || state.activity_filter.mentions_only
            || state.activity_filter.tag_mentions_only
            || !state.activity_filter.search_query.trim().is_empty()
        {
            tr("No matching activity.")
        } else {
            tr("No activity yet.")
        };
        list = list.push(
            container(text(empty_text).size(13).style(ui_text(Tone::Muted)))
                .width(Fill)
                .padding([20, 14]),
        );
    } else if state.activity_before.is_some() {
        list = list.push(
            container(
                button(
                    text(if state.activity_loading {
                        tr("Loading…")
                    } else {
                        tr("Load more")
                    })
                    .size(12)
                    .font(semibold()),
                )
                .padding([6, 12])
                .on_press_maybe((!state.activity_loading).then_some(AppMessage::LoadMoreActivityFeed))
                .style(ui_button(Tone::Surface, Tone::Hover, Tone::Accent, 6.0)),
            )
            .width(Fill)
            .center_x(Fill)
            .padding([10, 0]),
        );
    }

    container(
        column![
            top,
            scrollable(list)
                .id("activity-list")
                .height(Fill)
                .style(ui_scroll),
        ]
        .height(Fill),
    )
    .width(width)
    .height(Fill)
    .style(ui_surface(Tone::Sidebar, false, 0.0))
    .into()
}

fn activity_row(
    state: &TeamsApp,
    item: &ActivityItem,
    preview_chars: usize,
) -> Element<'static, AppMessage> {
    let selected = state.selected_activity_id.as_deref() == Some(item.id.as_str());
    let unread = !item.is_read;

    let unread_dot: Element<'static, AppMessage> = if unread {
        container(space::horizontal())
            .width(5)
            .height(5)
            .style(ui_surface(Tone::Text, false, 3.0))
            .into()
    } else {
        space::horizontal().width(5).into()
    };

    let actor_label = if item.actor_name.trim().is_empty() {
        tr("Someone")
    } else {
        item.actor_name.as_str()
    };
    let avatar = state.photo_avatar(actor_label, item.actor_id.as_deref(), 36.0);
    let badge = activity_kind_badge(&item.kind);
    let avatar_slot = stack![
        container(avatar)
            .width(42)
            .height(42)
            .align_x(Alignment::Start)
            .align_y(Alignment::Start),
        container(badge)
            .width(42)
            .height(42)
            .align_x(Alignment::End)
            .align_y(Alignment::End),
    ];

    let known_title = item.source_thread_id.as_deref().and_then(|thread_id| {
        state
            .chats
            .iter()
            .find(|chat| chat.id == thread_id)
            .map(|chat| chat.title.as_str())
    });
    let headline = activity::headline(item);
    let context = activity::context_label(item, known_title);

    let top_row = row![
        text(headline)
            .size(13.5)
            .width(Fill)
            .font(if unread || selected {
                semibold()
            } else {
                typography::regular()
            })
            .style(ui_text(Tone::Text)),
        text(item.time_label.clone())
            .size(11.5)
            .style(ui_text(Tone::Secondary)),
    ]
    .spacing(8)
    .align_y(Alignment::Start);

    let mut body = column![top_row].spacing(2).width(Fill);
    if !item.preview.trim().is_empty() {
        body = body.push(
            text(preview_line(&item.preview, preview_chars))
                .size(12.5)
                .style(ui_text(Tone::Secondary)),
        );
    }
    if !context.trim().is_empty() {
        body = body.push(
            text(preview_line(&context, preview_chars))
                .size(11.5)
                .style(ui_text(Tone::Muted)),
        );
    }

    let content = row![unread_dot, avatar_slot, body]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Fill);

    button(content)
        .width(Fill)
        .padding([10, 10])
        .on_press(AppMessage::SelectActivityItem(item.id.clone()))
        .style(move |theme, status| {
            let background = if selected {
                tone(theme, Tone::Selected)
            } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
                tone(theme, Tone::Hover)
            } else {
                Color::TRANSPARENT
            };
            button::Style {
                background: Some(Background::Color(background)),
                text_color: tone(theme, Tone::Text),
                border: Border::default()
                    .rounded(6.0)
                    .color(if selected {
                        tone(theme, Tone::Border)
                    } else {
                        Color::TRANSPARENT
                    })
                    .width(if selected { 1.0 } else { 0.0 }),
                ..button::Style::default()
            }
        })
        .into()
}

fn activity_kind_badge(kind: &ActivityKind) -> Element<'static, AppMessage> {
    match kind {
        ActivityKind::Reaction(subtype) => {
            let token = activity::reaction_catalog_token(subtype);
            container(reaction_catalog::glyph(&token, 18.0))
                .width(20)
                .height(20)
                .center_x(20)
                .center_y(20)
                .into()
        }
        ActivityKind::MentionEveryone | ActivityKind::MentionTag => {
            container(icon_tint(Icon::MentionEveryone, 12.0, rgb(0xFF9F5A)))
                .width(20)
                .height(20)
                .center_x(20)
                .center_y(20)
                .style(|theme| container::Style {
                    background: Some(Background::Color(rgb(0x5E2609))),
                    border: Border::default()
                        .rounded(10.0)
                        .color(tone(theme, Tone::Sidebar))
                        .width(1.5),
                    ..container::Style::default()
                })
                .into()
        }
        ActivityKind::MentionPerson => container(icon_tint(Icon::Mention, 11.0, Color::WHITE))
            .width(20)
            .height(20)
            .center_x(20)
            .center_y(20)
            .style(|theme| container::Style {
                background: Some(Background::Color(rgb(0xC43E1C))),
                border: Border::default()
                    .rounded(10.0)
                    .color(tone(theme, Tone::Sidebar))
                    .width(1.5),
                ..container::Style::default()
            })
            .into(),
        ActivityKind::Reply => container(icon_tone(Icon::Reply, Tone::OnPrimary, 11.0))
            .width(20)
            .height(20)
            .center_x(20)
            .center_y(20)
            .style(|theme| container::Style {
                background: Some(Background::Color(tone(theme, Tone::Primary))),
                border: Border::default()
                    .rounded(10.0)
                    .color(tone(theme, Tone::Sidebar))
                    .width(1.5),
                ..container::Style::default()
            })
            .into(),
        ActivityKind::MissedCall => container(icon_tone(Icon::Phone, Tone::OnPrimary, 11.0))
            .width(20)
            .height(20)
            .center_x(20)
            .center_y(20)
            .style(|theme| container::Style {
                background: Some(Background::Color(tone(theme, Tone::PresenceBusy))),
                border: Border::default()
                    .rounded(10.0)
                    .color(tone(theme, Tone::Sidebar))
                    .width(1.5),
                ..container::Style::default()
            })
            .into(),
        ActivityKind::Other(_) => container(icon_tone(Icon::Activity, Tone::OnPrimary, 11.0))
            .width(20)
            .height(20)
            .center_x(20)
            .center_y(20)
            .style(|theme| container::Style {
                background: Some(Background::Color(tone(theme, Tone::Primary))),
                border: Border::default()
                    .rounded(10.0)
                    .color(tone(theme, Tone::Sidebar))
                    .width(1.5),
                ..container::Style::default()
            })
            .into(),
    }
}

pub fn empty_detail() -> Element<'static, AppMessage> {
    container(
        column![
            icon_tone(Icon::Activity, Tone::Muted, 36.0),
            text(tr("Select an activity to view it here."))
                .size(14)
                .style(ui_text(Tone::Secondary)),
        ]
        .spacing(12)
        .align_x(Alignment::Center),
    )
    .width(Fill)
    .height(Fill)
    .center_x(Fill)
    .center_y(Fill)
    .style(ui_surface(Tone::Canvas, false, 0.0))
    .into()
}
