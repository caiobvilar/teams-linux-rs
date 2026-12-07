//! Theme-tinted SVG icons. Handles are built once: constructing one hashes the
//! whole file, and the renderer caches the raster by that id.
use crate::appearance::{teams_theme, tone, ui_button, ui_surface, ui_text, Tone};
use crate::i18n::tr;
use crate::preferences::Appearance;
use super::AppMessage;
use iced::widget::{button, container, row, svg, text, tooltip};
use iced::{Alignment, Background, Border, Color, Element, Fill, Theme};
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Camera,
    CameraOff,
    Microphone,
    MicrophoneOff,
    Speaker,
    AudioSelected,
    Muted,
    Refresh,
    Theme,
    Activity,
    Chat,
    Teams,
    Calendar,
    Calls,
    Files,
    More,
    Apps,
    Search,
    NewChat,
    GroupMembers,
    Send,
    Attachment,
    Format,
    Settings,
    Back,
    ChevronRight,
    ChevronLeft,
    External,
    StatusNote,
    WorkLocation,
    Check,
    Eye,
    Reaction,
    Reply,
    Copy,
    Edit,
    Delete,
    Mention,
    MentionEveryone,
    Drafts,
    ChevronDown,
    QuoteReply,
    Premium,
    Help,
    Feedback,
    Keyboard,
    Phone,
    Dismiss,
    TextBold,
    TextItalic,
    TextUnderline,
    TextStrike,
    TextBullets,
    TextNumbered,
    TextColor,
    TextHighlight,
    Table,
    TextSize,
    CodeBlock,
    Link,
    Preview,
    Clock,
    Location,
    Description,
    Notebook,
    CalendarAdd,
    EmojiClock,
    EmojiEdit,
    EmojiFace,
    EmojiHands,
    EmojiPeople,
    EmojiAnimals,
    EmojiFood,
    EmojiPlaces,
    EmojiObjects,
    EmojiSports,
    EmojiSymbols,
}

const ICONS: [Icon; 77] = [
    Icon::Camera,
    Icon::CameraOff,
    Icon::Microphone,
    Icon::MicrophoneOff,
    Icon::Speaker,
    Icon::AudioSelected,
    Icon::Muted,
    Icon::Refresh,
    Icon::Theme,
    Icon::Activity,
    Icon::Chat,
    Icon::Teams,
    Icon::Calendar,
    Icon::Calls,
    Icon::Files,
    Icon::More,
    Icon::Apps,
    Icon::Search,
    Icon::NewChat,
    Icon::GroupMembers,
    Icon::Send,
    Icon::Attachment,
    Icon::Format,
    Icon::Settings,
    Icon::Back,
    Icon::ChevronRight,
    Icon::ChevronLeft,
    Icon::External,
    Icon::StatusNote,
    Icon::WorkLocation,
    Icon::Check,
    Icon::Eye,
    Icon::Reaction,
    Icon::Reply,
    Icon::Copy,
    Icon::Edit,
    Icon::Delete,
    Icon::Mention,
    Icon::MentionEveryone,
    Icon::Drafts,
    Icon::ChevronDown,
    Icon::QuoteReply,
    Icon::Premium,
    Icon::Help,
    Icon::Feedback,
    Icon::Keyboard,
    Icon::Phone,
    Icon::Dismiss,
    Icon::TextBold,
    Icon::TextItalic,
    Icon::TextUnderline,
    Icon::TextStrike,
    Icon::TextBullets,
    Icon::TextNumbered,
    Icon::TextColor,
    Icon::TextHighlight,
    Icon::Table,
    Icon::TextSize,
    Icon::CodeBlock,
    Icon::Link,
    Icon::Preview,
    Icon::Clock,
    Icon::Location,
    Icon::Description,
    Icon::Notebook,
    Icon::CalendarAdd,
    Icon::EmojiClock,
    Icon::EmojiEdit,
    Icon::EmojiFace,
    Icon::EmojiHands,
    Icon::EmojiPeople,
    Icon::EmojiAnimals,
    Icon::EmojiFood,
    Icon::EmojiPlaces,
    Icon::EmojiObjects,
    Icon::EmojiSports,
    Icon::EmojiSymbols,
];

fn icon_bytes(icon: Icon) -> &'static [u8] {
    match icon {
        Icon::Camera => include_bytes!("../assets/icons/camera.svg"),
        Icon::CameraOff => include_bytes!("../assets/icons/camera-off.svg"),
        Icon::Microphone => include_bytes!("../assets/icons/microphone.svg"),
        Icon::MicrophoneOff => include_bytes!("../assets/icons/microphone-off.svg"),
        Icon::Speaker => include_bytes!("../assets/icons/speaker.svg"),
        Icon::AudioSelected => include_bytes!("../assets/icons/audio-selected.svg"),
        Icon::Refresh => include_bytes!("../assets/icons/refresh.svg"),
        Icon::Muted => include_bytes!("../assets/icons/muted.svg"),
        Icon::Theme => include_bytes!("../assets/icons/theme.svg"),
        Icon::Activity => include_bytes!("../assets/icons/activity.svg"),
        Icon::Chat => include_bytes!("../assets/icons/chat.svg"),
        Icon::Teams => include_bytes!("../assets/icons/teams.svg"),
        Icon::Calendar => include_bytes!("../assets/icons/calendar.svg"),
        Icon::Clock => include_bytes!("../assets/icons/clock.svg"),
        Icon::Location => include_bytes!("../assets/icons/location.svg"),
        Icon::Description => include_bytes!("../assets/icons/description.svg"),
        Icon::Notebook => include_bytes!("../assets/icons/notebook.svg"),
        Icon::CalendarAdd => include_bytes!("../assets/icons/calendar-add.svg"),
        Icon::Calls => include_bytes!("../assets/icons/calls.svg"),
        Icon::Files => include_bytes!("../assets/icons/files.svg"),
        Icon::More => include_bytes!("../assets/icons/more.svg"),
        Icon::Apps => include_bytes!("../assets/icons/apps.svg"),
        Icon::Search => include_bytes!("../assets/icons/search.svg"),
        Icon::NewChat => include_bytes!("../assets/icons/new-chat.svg"),
        Icon::GroupMembers => include_bytes!("../assets/icons/group-members.svg"),
        Icon::Send => include_bytes!("../assets/icons/send.svg"),
        Icon::Attachment => include_bytes!("../assets/icons/attach.svg"),
        Icon::Format => include_bytes!("../assets/icons/format.svg"),
        Icon::Settings => include_bytes!("../assets/icons/settings.svg"),
        Icon::Back => include_bytes!("../assets/icons/back.svg"),
        Icon::ChevronRight => include_bytes!("../assets/icons/chevron-right.svg"),
        Icon::ChevronLeft => include_bytes!("../assets/icons/chevron-left.svg"),
        Icon::External => include_bytes!("../assets/icons/external.svg"),
        Icon::StatusNote => include_bytes!("../assets/icons/status-note.svg"),
        Icon::WorkLocation => include_bytes!("../assets/icons/work-location.svg"),
        Icon::Check => include_bytes!("../assets/icons/check.svg"),
        Icon::Eye => include_bytes!("../assets/icons/eye.svg"),
        Icon::Reaction => include_bytes!("../assets/icons/reaction.svg"),
        Icon::Reply => include_bytes!("../assets/icons/reply.svg"),
        Icon::Copy => include_bytes!("../assets/icons/copy.svg"),
        Icon::Edit => include_bytes!("../assets/icons/edit.svg"),
        Icon::Delete => include_bytes!("../assets/icons/delete.svg"),
        Icon::MentionEveryone => include_bytes!("../assets/icons/mention-everyone.svg"),
        Icon::Mention => include_bytes!("../assets/icons/mention.svg"),
        Icon::Drafts => include_bytes!("../assets/icons/drafts.svg"),
        Icon::ChevronDown => include_bytes!("../assets/icons/chevron-down.svg"),
        Icon::Premium => include_bytes!("../assets/icons/premium.svg"),
        Icon::Help => include_bytes!("../assets/icons/help.svg"),
        Icon::Feedback => include_bytes!("../assets/icons/feedback.svg"),
        Icon::Keyboard => include_bytes!("../assets/icons/keyboard.svg"),
        Icon::Phone => include_bytes!("../assets/icons/phone.svg"),
        Icon::Dismiss => include_bytes!("../assets/icons/dismiss.svg"),
        Icon::QuoteReply => include_bytes!("../assets/icons/quote-reply.svg"),
        Icon::TextBold => include_bytes!("../assets/icons/text-bold.svg"),
        Icon::TextItalic => include_bytes!("../assets/icons/text-italic.svg"),
        Icon::TextUnderline => include_bytes!("../assets/icons/text-underline.svg"),
        Icon::TextStrike => include_bytes!("../assets/icons/text-strike.svg"),
        Icon::TextBullets => include_bytes!("../assets/icons/text-bullets.svg"),
        Icon::TextNumbered => include_bytes!("../assets/icons/text-numbered.svg"),
        Icon::TextColor => include_bytes!("../assets/icons/text-color.svg"),
        Icon::TextHighlight => include_bytes!("../assets/icons/text-highlight.svg"),
        Icon::Table => include_bytes!("../assets/icons/table.svg"),
        Icon::TextSize => include_bytes!("../assets/icons/text-size.svg"),
        Icon::CodeBlock => include_bytes!("../assets/icons/code-block.svg"),
        Icon::Link => include_bytes!("../assets/icons/link.svg"),
        Icon::Preview => include_bytes!("../assets/icons/preview.svg"),
        Icon::EmojiEdit => include_bytes!("../assets/icons/emoji-edit.svg"),
        Icon::EmojiClock => include_bytes!("../assets/icons/emoji-clock.svg"),
        Icon::EmojiFace => include_bytes!("../assets/icons/emoji-face.svg"),
        Icon::EmojiHands => include_bytes!("../assets/icons/emoji-hands.svg"),
        Icon::EmojiPeople => include_bytes!("../assets/icons/emoji-people.svg"),
        Icon::EmojiAnimals => include_bytes!("../assets/icons/emoji-animals.svg"),
        Icon::EmojiFood => include_bytes!("../assets/icons/emoji-food.svg"),
        Icon::EmojiPlaces => include_bytes!("../assets/icons/emoji-places.svg"),
        Icon::EmojiObjects => include_bytes!("../assets/icons/emoji-objects.svg"),
        Icon::EmojiSports => include_bytes!("../assets/icons/emoji-sports.svg"),
        Icon::EmojiSymbols => include_bytes!("../assets/icons/emoji-symbols.svg"),
    }
}

fn icon_handle(icon: Icon) -> svg::Handle {
    static HANDLES: OnceLock<Vec<svg::Handle>> = OnceLock::new();
    let handles = HANDLES.get_or_init(|| {
        ICONS
            .into_iter()
            .map(|icon| svg::Handle::from_memory(icon_bytes(icon)))
            .collect()
    });
    handles[icon as usize].clone()
}

fn shared_handle(slot: &'static OnceLock<svg::Handle>, bytes: &'static [u8]) -> svg::Handle {
    slot.get_or_init(|| svg::Handle::from_memory(bytes)).clone()
}

pub(crate) fn brand_logo(size: f32) -> Element<'static, AppMessage> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    svg(shared_handle(
        &HANDLE,
        include_bytes!("../assets/teams-linux-rs.svg"),
    ))
    .width(size)
    .height(size)
    .into()
}

pub(crate) fn spinner(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    svg(shared_handle(
        &HANDLE,
        include_bytes!("../assets/icons/startup-spinner.svg"),
    ))
    .width(size)
    .height(size)
}

pub(crate) fn icon_tone(icon_type: Icon, role: Tone, size: f32) -> Element<'static, AppMessage> {
    svg(icon_handle(icon_type))
        .width(size)
        .height(size)
        .style(move |theme, _| svg::Style {
            color: Some(tone(theme, role)),
        })
        .into()
}

pub(crate) fn icon_tint(icon_type: Icon, size: f32, color: Color) -> Element<'static, AppMessage> {
    svg(icon_handle(icon_type))
        .width(size)
        .height(size)
        .style(move |_, _| svg::Style {
            color: Some(color),
        })
        .into()
}

pub(crate) fn hint<'a>(
    content: impl Into<Element<'a, AppMessage>>,
    label: impl Into<std::borrow::Cow<'a, str>>,
) -> Element<'a, AppMessage> {
    tooltip(
        content,
        container(text(label.into()).size(12).style(ui_text(Tone::Text)))
            .padding([7, 10])
            .style(ui_surface(Tone::Surface, true, 6.0)),
        tooltip::Position::Bottom,
    )
    .delay(std::time::Duration::from_millis(450))
    .into()
}

pub(crate) fn presence_tone(availability: crate::presence::Availability) -> Tone {
    use crate::presence::Availability;
    match availability {
        Availability::Available | Availability::AvailableIdle => Tone::PresenceAvailable,
        Availability::Busy | Availability::BusyIdle | Availability::DoNotDisturb => {
            Tone::PresenceBusy
        }
        Availability::BeRightBack | Availability::Away => Tone::PresenceAway,
        Availability::Offline => Tone::PresenceOffline,
        Availability::Unknown => Tone::Secondary,
    }
}

pub(crate) fn reaction_glyph(emoji: &str, size: f32) -> Element<'static, AppMessage> {
    if let Some(glyph) = crate::reaction_catalog::glyph(emoji, size) {
        return glyph;
    }
    static HANDLES: OnceLock<[svg::Handle; 6]> = OnceLock::new();
    let index = match emoji {
        "👍" => Some(0),
        "❤️" | "❤" => Some(1),
        "😂" => Some(2),
        "😮" => Some(3),
        "😢" => Some(4),
        "😠" => Some(5),
        _ => None,
    };
    if let Some(index) = index {
        let handles = HANDLES.get_or_init(|| {
            [
                svg::Handle::from_memory(include_bytes!("../assets/icons/reaction-like.svg").as_slice()),
                svg::Handle::from_memory(include_bytes!("../assets/icons/reaction-heart.svg").as_slice()),
                svg::Handle::from_memory(include_bytes!("../assets/icons/reaction-laugh.svg").as_slice()),
                svg::Handle::from_memory(
                    include_bytes!("../assets/icons/reaction-surprised.svg").as_slice(),
                ),
                svg::Handle::from_memory(include_bytes!("../assets/icons/reaction-sad.svg").as_slice()),
                svg::Handle::from_memory(include_bytes!("../assets/icons/reaction-angry.svg").as_slice()),
            ]
        });
        svg(handles[index].clone()).width(size).height(size).into()
    } else {
        text(emoji.to_owned())
            .size(size)
            .shaping(iced::widget::text::Shaping::Advanced)
            .into()
    }
}

pub(crate) fn reaction_chip_style(
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let mut style = ui_button(
            if selected { Tone::Selected } else { Tone::Surface },
            Tone::Hover,
            Tone::Text,
            13.0,
        )(theme, status);
        style.border = Border::default().rounded(13).width(if selected { 1.5 } else { 1.0 }).color(
            tone(
                theme,
                if selected { Tone::Accent } else { Tone::MenuBorder },
            ),
        );
        style
    }
}

pub(crate) fn message_action_icon(
    icon: Icon,
    label: impl Into<std::borrow::Cow<'static, str>>,
    action: Option<AppMessage>,
) -> Element<'static, AppMessage> {
    let quote = matches!(&icon, Icon::QuoteReply);
    hint(
        button(
            container(icon_tone(icon, Tone::Secondary, if quote { 20.0 } else { 18.0 }))
                .width(Fill)
                .height(Fill)
                .center_x(Fill)
                .center_y(Fill),
        )
        .width(30)
        .height(30)
        .padding(0)
        .on_press_maybe(action)
        .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Text, 4.0)),
        label.into(),
    )
}

pub(crate) fn message_menu_action(
    icon: Icon,
    label: &'static str,
    action: Option<AppMessage>,
    role: Tone,
) -> Element<'static, AppMessage> {
    button(
        row![
            icon_tone(icon, role, 18.0),
            text(label).size(13).width(Fill)
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([8, 10])
    .on_press_maybe(action)
    .style(ui_button(Tone::Transparent, Tone::Hover, role, 4.0))
    .into()
}

pub(crate) fn message_popup_style(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(tone(theme, Tone::Surface))),
        border: Border::default()
            .rounded(8.0)
            .color(tone(theme, Tone::MenuBorder))
            .width(1.0),
        shadow: iced::Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.36),
            offset: iced::Vector::new(0.0, 4.0),
            blur_radius: 14.0,
        },
        ..Default::default()
    }
}

pub(crate) fn presence_icon(
    availability: crate::presence::Availability,
    activity: crate::presence::Activity,
    size: f32,
    appearance: Appearance,
) -> Element<'static, AppMessage> {
    if activity == crate::presence::Activity::Presenting {
        return presenting_icon(size, appearance);
    }
    static HANDLES: OnceLock<[[svg::Handle; 6]; 2]> = OnceLock::new();
    let handles = HANDLES.get_or_init(|| {
        let sources: [&[u8]; 6] = [
            include_bytes!("../assets/icons/presence-available.svg"),
            include_bytes!("../assets/icons/presence-busy.svg"),
            include_bytes!("../assets/icons/presence-away.svg"),
            include_bytes!("../assets/icons/presence-dnd.svg"),
            include_bytes!("../assets/icons/presence-offline.svg"),
            include_bytes!("../assets/icons/presence-unknown.svg"),
        ];
        let states = [
            crate::presence::Availability::Available,
            crate::presence::Availability::Busy,
            crate::presence::Availability::Away,
            crate::presence::Availability::DoNotDisturb,
            crate::presence::Availability::Offline,
            crate::presence::Availability::Unknown,
        ];
        [Appearance::Light, Appearance::Dark].map(|appearance| {
            let theme = teams_theme(appearance);
            std::array::from_fn(|index| tinted_svg(sources[index], tone(&theme, presence_tone(states[index]))))
        })
    });
    let index = match availability {
        crate::presence::Availability::Available | crate::presence::Availability::AvailableIdle => 0,
        crate::presence::Availability::Busy | crate::presence::Availability::BusyIdle => 1,
        crate::presence::Availability::BeRightBack | crate::presence::Availability::Away => 2,
        crate::presence::Availability::DoNotDisturb => 3,
        crate::presence::Availability::Offline => 4,
        crate::presence::Availability::Unknown => 5,
    };
    let theme_index = usize::from(appearance == Appearance::Dark);
    svg(handles[theme_index][index].clone())
        .width(size)
        .height(size)
        .into()
}

fn presenting_icon(size: f32, appearance: Appearance) -> Element<'static, AppMessage> {
    static HANDLES: OnceLock<[svg::Handle; 2]> = OnceLock::new();
    let handles = HANDLES.get_or_init(|| {
        [Appearance::Light, Appearance::Dark].map(|appearance| {
            let color = tone(&teams_theme(appearance), Tone::PresenceBusy);
            tinted_svg(include_bytes!("../assets/icons/presence-presenting.svg"), color)
        })
    });
    svg(handles[usize::from(appearance == Appearance::Dark)].clone())
        .width(size)
        .height(size)
        .into()
}

fn css_rgb(color: Color) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        (color.r * 255.0).round() as u8,
        (color.g * 255.0).round() as u8,
        (color.b * 255.0).round() as u8,
    )
}

fn tinted_svg(source: &[u8], color: Color) -> svg::Handle {
    let source = String::from_utf8_lossy(source).replace("currentColor", &css_rgb(color));
    svg::Handle::from_memory(source.into_bytes())
}

pub(crate) fn toolbar_icon(icon_type: Icon) -> Element<'static, AppMessage> {
    let label = match icon_type {
        Icon::Calls => tr("Calls are in development"),
        Icon::NewChat => tr("New chat"),
        Icon::Search => tr("Search in this conversation is in development"),
        _ => tr("More options are in development"),
    };
    hint(
        button(icon_tone(icon_type, Tone::Muted, 19.0))
            .padding(9)
            .on_press_maybe(matches!(icon_type, Icon::NewChat).then_some(AppMessage::OpenNewConversation))
            .style(ui_button(Tone::Transparent, Tone::Hover, Tone::Muted, 6.0)),
        label,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_order_matches_discriminant() {
        for (index, icon) in ICONS.into_iter().enumerate() {
            assert_eq!(icon as usize, index);
        }
    }

    #[test]
    fn icon_handle_reuses_the_same_allocation() {
        let first = icon_handle(Icon::Chat);
        let second = icon_handle(Icon::Chat);
        assert_eq!(
            first.data() as *const _,
            second.data() as *const _,
            "rebuilding the handle would hash and allocate the SVG again"
        );
        let fresh = svg::Handle::from_memory(icon_bytes(Icon::Chat));
        assert_ne!(first.data() as *const _, fresh.data() as *const _);
    }
}
