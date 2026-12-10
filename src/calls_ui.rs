//! Calls (`Chamadas`) section UI: dialer, `48:calllogs` call history, active invitations,
//! and Speed dial panel matching the official Teams desktop layout.
use crate::call_history::{CallHistoryFilter, CallHistoryItem};
use crate::i18n::tr;
use crate::*;
use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Fill};

pub fn view(state: &TeamsApp, width: f32) -> Element<'_, AppMessage> {
    let compact = width < 920.0;
    let show_speed_dial = width >= 1120.0;

    let app_badge = container(icon_tint(Icon::Calls, 16.0, Color::WHITE))
        .width(28)
        .height(28)
        .center_x(28)
        .center_y(28)
        .style(ui_surface(Tone::Primary, false, 6.0));

    let personal_tab = column![
        text(tr("Personal"))
            .size(13.5)
            .font(semibold())
            .style(ui_text(Tone::Text)),
        container(space::horizontal())
            .width(52)
            .height(2)
            .style(ui_surface(Tone::Accent, false, 1.0)),
    ]
    .spacing(6)
    .align_x(Alignment::Center);

    let refresh_btn = hint(
        button(
            row![
                icon_tone(Icon::Refresh, Tone::Secondary, 15.0),
                text(tr("Refresh")).size(12.5),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([6, 10])
        .on_press_maybe((!state.call_history_loading).then_some(AppMessage::RefreshCallHistory))
        .style(ui_button(Tone::Surface, Tone::Hover, Tone::Text, 6.0)),
        tr("Refresh call history"),
    );

    let top_bar = container(
        row![
            app_badge,
            text(tr("Calls"))
                .size(18)
                .font(semibold())
                .style(ui_text(Tone::Text)),
            space::horizontal().width(16),
            personal_tab,
            space::horizontal(),
            refresh_btn,
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .height(appearance::metrics::CHAT_HEADER)
    .padding([0, 20])
    .center_y(appearance::metrics::CHAT_HEADER)
    .style(ui_surface(Tone::Canvas, false, 0.0));

    let mut body = column![top_bar, divider()].spacing(0).height(Fill);

    if !state.incoming_call_notices.is_empty() {
        body = body.push(incoming_invitations_banner(state));
        body = body.push(divider());
    }

    let columns: Element<'_, AppMessage> = if compact {
        column![
            container(dialer_panel(state))
                .width(Fill)
                .padding([12, 16]),
            divider(),
            history_panel(state),
        ]
        .height(Fill)
        .into()
    } else if show_speed_dial {
        row![
            container(dialer_panel(state))
                .width(268)
                .height(Fill)
                .padding([16, 16]),
            vertical_divider(),
            history_panel(state),
            vertical_divider(),
            container(speed_dial_panel(state))
                .width(292)
                .height(Fill)
                .padding([16, 16]),
        ]
        .height(Fill)
        .into()
    } else {
        row![
            container(dialer_panel(state))
                .width(252)
                .height(Fill)
                .padding([16, 14]),
            vertical_divider(),
            history_panel(state),
        ]
        .height(Fill)
        .into()
    };

    body = body.push(columns);

    container(body)
        .width(Fill)
        .height(Fill)
        .style(ui_surface(Tone::Canvas, false, 0.0))
        .into()
}

fn vertical_divider() -> Element<'static, AppMessage> {
    container(space::vertical())
        .width(1)
        .height(Fill)
        .style(ui_surface(Tone::Border, false, 0.0))
        .into()
}

fn dialer_panel(state: &TeamsApp) -> Element<'_, AppMessage> {
    let input = text_input(tr("Type a name"), &state.call_dial_query)
        .on_input(AppMessage::CallDialSearchChanged)
        .size(13.5)
        .padding([8, 12])
        .style(ui_input(true));

    let can_call = state.call_dial_selected.is_some() && state.native_call.is_none();
    let call_button = button(
        row![
            icon_tone(
                Icon::Calls,
                if can_call {
                    Tone::OnPrimary
                } else {
                    Tone::Muted
                },
                15.0,
            ),
            text(tr("Call"))
                .size(13.5)
                .font(semibold())
                .style(ui_text(if can_call {
                    Tone::OnPrimary
                } else {
                    Tone::Muted
                })),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([9, 14])
    .on_press_maybe(can_call.then_some(AppMessage::StartQuickCall))
    .style(ui_button(
        if can_call {
            Tone::Primary
        } else {
            Tone::Surface
        },
        if can_call {
            Tone::SelectedHover
        } else {
            Tone::Surface
        },
        if can_call {
            Tone::OnPrimary
        } else {
            Tone::Muted
        },
        6.0,
    ));

    let mut panel = column![input].spacing(10).width(Fill);

    if let Some(selected) = &state.call_dial_selected {
        panel = panel.push(
            container(
                row![
                    state.person_avatar(&selected.display_name, Some(&selected.id), 26.0),
                    column![
                        text(preview_line(&selected.display_name, 26))
                            .size(13)
                            .font(semibold())
                            .style(ui_text(Tone::Text)),
                        text(preview_line(&selected.email, 28))
                            .size(11)
                            .style(ui_text(Tone::Secondary)),
                    ]
                    .spacing(1)
                    .width(Fill),
                    button(icon_tone(Icon::Dismiss, Tone::Secondary, 13.0))
                        .padding(4)
                        .on_press(AppMessage::ClearQuickCallTarget)
                        .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 4.0)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([8, 10])
            .style(ui_surface(Tone::Surface, true, 6.0)),
        );
    }

    panel = panel.push(call_button);

    if state.call_dial_loading {
        panel = panel.push(
            text(tr("Searching people…"))
                .size(12)
                .style(ui_text(Tone::Secondary)),
        );
    } else if !state.call_dial_results.is_empty() && state.call_dial_selected.is_none() {
        let mut results = column![].spacing(2);
        for person in state.call_dial_results.iter().take(8) {
            results = results.push(
                button(
                    row![
                        state.person_avatar(&person.display_name, Some(&person.id), 28.0),
                        column![
                            text(preview_line(&person.display_name, 28))
                                .size(13)
                                .font(semibold())
                                .style(ui_text(Tone::Text)),
                            text(preview_line(&person.email, 30))
                                .size(11)
                                .style(ui_text(Tone::Secondary)),
                        ]
                        .spacing(1)
                        .width(Fill),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding([7, 8])
                .on_press(AppMessage::SelectQuickCallTarget(person.clone()))
                .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 6.0)),
            );
        }
        panel = panel.push(
            container(scrollable(results).height(iced::Length::Shrink).style(ui_scroll))
                .width(Fill)
                .max_height(280)
                .padding(4)
                .style(ui_surface(Tone::Surface, true, 8.0)),
        );
    }

    panel.into()
}

fn history_panel(state: &TeamsApp) -> Element<'_, AppMessage> {
    let pill = |label: &'static str, filter: CallHistoryFilter| {
        let selected = state.call_history_filter == filter;
        button(text(label).size(12.5).font(if selected {
            semibold()
        } else {
            typography::regular()
        }))
        .padding([4, 12])
        .on_press(AppMessage::SetCallHistoryFilter(filter))
        .style(appearance::ui_filter(selected))
    };

    let header = container(
        row![
            text(tr("History"))
                .size(15)
                .font(semibold())
                .style(ui_text(Tone::Text)),
            space::horizontal(),
            row![
                pill(tr("All"), CallHistoryFilter::All),
                pill(tr("Missed"), CallHistoryFilter::Missed),
                pill(tr("Incoming"), CallHistoryFilter::Incoming),
                pill(tr("Outgoing"), CallHistoryFilter::Outgoing),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .wrap(),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([14, 20]);

    let mut list = column![].spacing(2).padding([0, 12]);

    if let Some(error) = state.call_history_error.as_deref() {
        list = list.push(
            container(
                row![
                    text(error.to_owned())
                        .size(12.5)
                        .width(Fill)
                        .style(ui_text(Tone::Danger)),
                    button(text(tr("Try again")).size(12).font(semibold()))
                        .padding([5, 10])
                        .on_press(AppMessage::RefreshCallHistory)
                        .style(ui_button(Tone::Surface, Tone::Hover, Tone::Accent, 4.0)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([10, 12]),
        );
    }

    let mut visible_count = 0usize;
    for item in &state.call_history_items {
        if !item.matches_filter(state.call_history_filter) {
            continue;
        }
        visible_count += 1;
        list = list.push(history_row(state, item));
    }

    if visible_count == 0 {
        let msg = if state.call_history_loading {
            tr("Loading call history…")
        } else if state.call_history_filter != CallHistoryFilter::All {
            tr("No calls match this filter.")
        } else {
            tr("No calls in history yet.")
        };
        list = list.push(
            container(text(msg).size(13.5).style(ui_text(Tone::Secondary)))
                .width(Fill)
                .padding([24, 16]),
        );
    } else if state.call_history_before.is_some() {
        list = list.push(
            container(
                button(
                    text(if state.call_history_loading {
                        tr("Loading…")
                    } else {
                        tr("Load more")
                    })
                    .size(12.5)
                    .font(semibold()),
                )
                .padding([7, 14])
                .on_press_maybe(
                    (!state.call_history_loading).then_some(AppMessage::LoadMoreCallHistory),
                )
                .style(ui_button(Tone::Surface, Tone::Hover, Tone::Accent, 6.0)),
            )
            .width(Fill)
            .center_x(Fill)
            .padding([12, 0]),
        );
    }

    column![
        header,
        scrollable(list)
            .id("call-history-list")
            .height(Fill)
            .style(ui_scroll),
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

fn history_row(state: &TeamsApp, item: &CallHistoryItem) -> Element<'static, AppMessage> {
    let known_chat = item.thread_id.as_deref().and_then(|thread_id| {
        state
            .chats
            .iter()
            .find(|chat| chat.id == thread_id)
    });
    let known_title = known_chat.map(|chat| chat.title.as_str());
    let title = item.title(known_title);
    let subtitle = item.subtitle();
    let missed = item.is_missed();

    let avatar: Element<'static, AppMessage> = if let Some(chat) = known_chat.filter(|_| item.is_group) {
        state.chat_avatar(chat, 36.0)
    } else if item.is_group {
        container(icon_tone(Icon::Teams, Tone::OnPrimary, 18.0))
            .width(36)
            .height(36)
            .center_x(36)
            .center_y(36)
            .style(ui_surface(Tone::Primary, false, 18.0))
            .into()
    } else {
        state.person_avatar(&title, item.peer_id.as_deref(), 36.0)
    };

    let status_tone = if missed {
        Tone::Danger
    } else {
        Tone::Secondary
    };
    let status_icon = icon_tone(Icon::Calls, status_tone, 12.0);
    let status_row = row![
        status_icon,
        text(preview_line(&subtitle, 56))
            .size(12.5)
            .style(ui_text(status_tone)),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let left_col = column![
        text(preview_line(&title, 64))
            .size(14)
            .font(semibold())
            .style(ui_text(Tone::Text)),
        status_row,
    ]
    .spacing(3)
    .width(Fill);

    let mut right_col = column![
        text(item.date_label.clone())
            .size(12)
            .style(ui_text(Tone::Secondary)),
    ]
    .spacing(3)
    .align_x(Alignment::End);

    if !item.duration_label.is_empty() {
        right_col = right_col.push(
            text(item.duration_label.clone())
                .size(12)
                .style(ui_text(Tone::Muted)),
        );
    }

    let can_callback = (item.peer_id.is_some() || item.thread_id.is_some()) && state.native_call.is_none();

    let content = row![avatar, left_col, right_col]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Fill);

    button(content)
        .width(Fill)
        .padding([10, 12])
        .on_press_maybe(can_callback.then(|| AppMessage::CallFromHistory(item.id.clone())))
        .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 6.0))
        .into()
}

fn speed_dial_panel(state: &TeamsApp) -> Element<'_, AppMessage> {
    let header = row![
        text(tr("Speed dial"))
            .size(15)
            .font(semibold())
            .style(ui_text(Tone::Text)),
        space::horizontal(),
        hint(
            button(icon_tone(
                Icon::GroupMembers,
                if state.speed_dial_add_open {
                    Tone::Accent
                } else {
                    Tone::Secondary
                },
                16.0,
            ))
            .padding(6)
            .on_press(AppMessage::ToggleSpeedDialAdd)
            .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 4.0)),
            tr("Add to speed dial"),
        ),
    ]
    .align_y(Alignment::Center);

    let mut col = column![header].spacing(12).height(Fill).width(Fill);

    if state.speed_dial_add_open {
        col = col.push(
            text_input(tr("Search for a person…"), &state.speed_dial_query)
                .on_input(AppMessage::SpeedDialSearchChanged)
                .size(13)
                .padding([7, 10])
                .style(ui_input(true)),
        );
        if state.speed_dial_loading {
            col = col.push(
                text(tr("Searching people…"))
                    .size(12)
                    .style(ui_text(Tone::Secondary)),
            );
        } else if !state.speed_dial_results.is_empty() {
            let mut results = column![].spacing(2);
            for person in state.speed_dial_results.iter().take(6) {
                results = results.push(
                    button(
                        row![
                            state.person_avatar(&person.display_name, Some(&person.id), 26.0),
                            text(preview_line(&person.display_name, 26))
                                .size(13)
                                .width(Fill)
                                .style(ui_text(Tone::Text)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .padding([6, 8])
                    .on_press(AppMessage::AddSpeedDialContact(person.clone()))
                    .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 6.0)),
                );
            }
            col = col.push(
                container(results)
                    .width(Fill)
                    .padding(4)
                    .style(ui_surface(Tone::Surface, true, 8.0)),
            );
        }
    }

    if state.speed_dial_contacts.is_empty() && !state.speed_dial_add_open {
        let empty = container(
            column![
                container(icon_tone(Icon::GroupMembers, Tone::Accent, 30.0))
                    .width(64)
                    .height(64)
                    .center_x(64)
                    .center_y(64)
                    .style(ui_surface(Tone::Surface, true, 32.0)),
                text(tr("Add people to speed dial for quick access."))
                    .size(13)
                    .align_x(Alignment::Center)
                    .style(ui_text(Tone::Secondary)),
                button(
                    row![
                        icon_tone(Icon::GroupMembers, Tone::Text, 14.0),
                        text(tr("Add")).size(13).font(semibold()),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([7, 14])
                .on_press(AppMessage::ToggleSpeedDialAdd)
                .style(ui_button(Tone::Surface, Tone::Hover, Tone::Text, 6.0)),
            ]
            .spacing(12)
            .align_x(Alignment::Center),
        )
        .width(Fill)
        .height(Fill)
        .center_x(Fill)
        .center_y(Fill);
        col = col.push(empty);
    } else if !state.speed_dial_contacts.is_empty() {
        let mut contacts = column![].spacing(6);
        for person in &state.speed_dial_contacts {
            let can_call = state.native_call.is_none();
            contacts = contacts.push(
                container(
                    row![
                        state.person_avatar(&person.display_name, Some(&person.id), 32.0),
                        column![
                            text(preview_line(&person.display_name, 22))
                                .size(13)
                                .font(semibold())
                                .style(ui_text(Tone::Text)),
                            text(preview_line(&person.email, 24))
                                .size(11)
                                .style(ui_text(Tone::Secondary)),
                        ]
                        .spacing(1)
                        .width(Fill),
                        hint(
                            button(icon_tone(Icon::Calls, Tone::Accent, 15.0))
                                .padding(6)
                                .on_press_maybe(
                                    can_call.then(|| AppMessage::CallSpeedDialContact(person.clone()))
                                )
                                .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Accent, 6.0)),
                            tr("Call"),
                        ),
                        hint(
                            button(icon_tone(Icon::Dismiss, Tone::Secondary, 13.0))
                                .padding(5)
                                .on_press(AppMessage::RemoveSpeedDialContact(person.id.clone()))
                                .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 4.0)),
                            tr("Remove"),
                        ),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding([8, 10])
                .style(ui_surface(Tone::Surface, true, 8.0)),
            );
        }
        col = col.push(scrollable(contacts).height(Fill).style(ui_scroll));
    }

    col.into()
}

fn incoming_invitations_banner(state: &TeamsApp) -> Element<'_, AppMessage> {
    let mut cards = column![].spacing(8);
    for notice in state.incoming_call_notices.iter().rev() {
        let caller = preview_line(&notice.caller_name, 64);
        let subtitle = notice
            .signal
            .subject
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| preview_line(s, 64))
            .unwrap_or_else(|| {
                if notice.is_video {
                    tr("Incoming video call").into()
                } else {
                    tr("Incoming audio call").into()
                }
            });
        let decline_btn = button(
            row![
                text("×").size(15).font(semibold()),
                text(tr("Decline")).size(12).font(semibold()),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([7, 12])
        .on_press(AppMessage::DeclineIncomingCall(notice.id.clone()))
        .style(|_, status| button::Style {
            background: Some(Background::Color(match status {
                button::Status::Hovered | button::Status::Pressed => appearance::rgb(0xa8283e),
                _ => appearance::rgb(0xc4314b),
            })),
            text_color: Color::WHITE,
            border: Border {
                radius: 6.0.into(),
                ..Border::default()
            },
            ..button::Style::default()
        });
        let accept_audio_btn = button(
            row![
                icon_tint(Icon::Calls, 14.0, Color::WHITE),
                text(tr("Accept")).size(12).font(semibold()),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([7, 12])
        .on_press(AppMessage::AnswerIncomingCall {
            id: notice.id.clone(),
            with_video: false,
        })
        .style(|_, status| button::Style {
            background: Some(Background::Color(match status {
                button::Status::Hovered | button::Status::Pressed => appearance::rgb(0x0b6a0b),
                _ => appearance::rgb(0x107c10),
            })),
            text_color: Color::WHITE,
            border: Border {
                radius: 6.0.into(),
                ..Border::default()
            },
            ..button::Style::default()
        });
        let mut actions = row![decline_btn, accept_audio_btn]
            .spacing(8)
            .align_y(Alignment::Center);
        if notice.is_video {
            let accept_video_btn = button(
                row![
                    icon_tint(Icon::Camera, 14.0, Color::WHITE),
                    text(tr("Video")).size(12).font(semibold()),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([7, 12])
            .on_press(AppMessage::AnswerIncomingCall {
                id: notice.id.clone(),
                with_video: true,
            })
            .style(|_, status| button::Style {
                background: Some(Background::Color(match status {
                    button::Status::Hovered | button::Status::Pressed => appearance::rgb(0x0b6a0b),
                    _ => appearance::rgb(0x107c10),
                })),
                text_color: Color::WHITE,
                border: Border {
                    radius: 6.0.into(),
                    ..Border::default()
                },
                ..button::Style::default()
            });
            actions = actions.push(accept_video_btn);
        }
        cards = cards.push(
            container(
                row![
                    column![
                        text(caller).size(14).font(semibold()).style(ui_text(Tone::Text)),
                        text(subtitle).size(12.5).style(ui_text(Tone::Secondary)),
                    ]
                    .spacing(2)
                    .width(Fill),
                    actions,
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([10, 14])
            .style(ui_surface(Tone::Surface, true, 8.0)),
        );
    }
    container(cards).width(Fill).padding([10, 20]).into()
}
