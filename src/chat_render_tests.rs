use super::*;
use iced::advanced::{
    Layout, layout, mouse,
    renderer::{self, Headless, Renderer as _},
    widget::{self, Operation, Tree},
};
use iced::{Pixels, Rectangle, Size, Vector};
use std::{borrow::Cow, path::PathBuf};

pub(crate) fn headless_renderer() -> iced::Renderer {
    typography::initialize(preferences::FontFamily::Inter);
    static FONTS: std::sync::Once = std::sync::Once::new();
    FONTS.call_once(|| {
        let mut fonts = iced::advanced::graphics::text::font_system().write().unwrap();
        for bytes in [
            typography::REGULAR_BYTES,
            typography::SEMIBOLD_BYTES,
            typography::INTER_REGULAR_BYTES,
            typography::INTER_SEMIBOLD_BYTES,
            typography::EMOJI_BYTES,
        ] {
            fonts.load_font(Cow::Borrowed(bytes));
        }
    });
    iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
        typography::for_family(preferences::FontFamily::Inter),
        Pixels(16.0),
        Some("wgpu"),
    ))
    .expect("local wgpu adapter for chat regression")
}

pub(crate) fn capture(
    renderer: &mut iced::Renderer,
    element: &Element<'_, AppMessage>,
    tree: &Tree,
    node: &layout::Node,
    theme: &Theme,
    size: Size<u32>,
    zoom: f32,
) -> Vec<u8> {
    let viewport = Rectangle::with_size(Size::new(size.width as f32 / zoom, size.height as f32 / zoom));
    renderer.reset(viewport);
    element.as_widget().draw(
        tree,
        renderer,
        theme,
        &renderer::Style { text_color: tone(theme, Tone::Text) },
        Layout::new(node),
        mouse::Cursor::Unavailable,
        &viewport,
    );
    Headless::screenshot(renderer, size, zoom, tone(theme, Tone::Canvas))
}

pub(crate) fn save_snapshot(name: &str, size: Size<u32>, rgba: &[u8]) {
    let Some(dir) = std::env::var_os("TEAMS_LINUX_TEST_SNAPSHOTS").map(PathBuf::from) else { return; };
    let file = std::fs::File::create(dir.join(name)).expect("create test snapshot");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), size.width, size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(rgba).unwrap();
}

#[derive(Default)]
struct HistoryBounds {
    viewport: Rectangle,
    content: Rectangle,
    offset: Vector,
    rows: HashMap<widget::Id, Rectangle>,
}

impl Operation for HistoryBounds {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
        visit(self);
    }

    fn container(&mut self, id: Option<&widget::Id>, bounds: Rectangle) {
        if let Some(id) = id {
            self.rows.insert(id.clone(), bounds);
        }
    }

    fn scrollable(
        &mut self,
        id: Option<&widget::Id>,
        bounds: Rectangle,
        content: Rectangle,
        translation: Vector,
        _: &mut dyn widget::operation::Scrollable,
    ) {
        if id == Some(&widget::Id::new("message-history")) {
            self.viewport = bounds;
            self.content = content;
            self.offset = translation;
        }
    }
}

#[test]
#[ignore = "requires a local GPU adapter; run explicitly for chat rendering"]
fn alert_history_renders_previous_cards_when_opened_from_cache() {
    let mut renderer = headless_renderer();
    let mut state = TeamsApp::from_client_id(String::new());
    state.preferences = Preferences {
        font_family: preferences::FontFamily::Inter,
        interface_zoom: 125,
        chat_sidebar_width: 464,
        roomy_lines: true,
        ..Default::default()
    };
    let alerts = state.selected_chat.clone().unwrap();
    let other = state.chats.iter().find(|chat| chat.id != alerts).unwrap().id.clone();
    let card = std::sync::Arc::new(message_body::Document::from_html(include_str!(
        "../tests/fixtures/workflow-adaptive-card.html"
    )).unwrap());
    for chat in &mut state.chats {
        if chat.id == alerts {
            chat.is_group = true;
            chat.title = "Alertas de demonstração".into();
        }
    }
    let messages: Vec<_> = (0..48).map(|index| {
        let is_card = (19..47).contains(&index);
        GraphMessage {
            id: format!("fixture-{index}"),
            author: if is_card { "Workflows" } else { "Marina Costa" }.into(),
            time: format!("13:{index:02}"),
            date: "21/11/2026".into(),
            body: format!("Mensagem de teste {index}"),
            rich: is_card.then(|| card.clone()),
            reply_to: (index == 47).then(|| "fixture-46".into()),
            quoted_context: (index == 47).then(|| quoted_reply::Context {
                message_id: "fixture-46".into(),
                sender: "28:12345678-1234-1234-1234-123456789abc".into(),
                author: "Workflows".into(),
                timestamp_ms: None,
                preview: "".into(),
            }),
            ..Default::default()
        }
    }).collect();
    state.messages = messages.clone();
    state.commit_visible_history();
    let size = Size::new(2560, 1373);
    let zoom = 1.25;
    let logical = Size::new(size.width as f32 / zoom, size.height as f32 / zoom);
    let limits = layout::Limits::new(Size::ZERO, logical);
    let mut tree = Tree::new(view_impl(&state).as_widget());
    for chat in [&other, &alerts] {
        // Use the real conversation cache with a synthetic, disconnected account.
        state.demo_mode = false;
        drop(update(&mut state, AppMessage::SelectConversation(chat.clone())));
        state.demo_mode = true;
        let mut element = view_impl(&state);
        tree.diff(element.as_widget());
        element.as_widget_mut().layout(&mut tree, &renderer, &limits);
    }
    assert!(state.messages == messages, "the cache restored all the same messages");

    let mut element = view_impl(&state);
    tree.diff(element.as_widget());
    let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let mut measured = HistoryBounds::default();
    element.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut measured);
    let last = measured.rows[&history_scroll::message_anchor("fixture-47")] - measured.offset;
    let prior = measured.rows[&history_scroll::message_anchor("fixture-46")] - measured.offset;
    assert!(last.intersects(&measured.viewport), "latest row {last:?}, viewport {:?}", measured.viewport);
    assert!(prior.intersects(&measured.viewport), "previous card {prior:?}, viewport {:?}, content {:?}", measured.viewport, measured.content);

    let theme = teams_theme(state.preferences.appearance);
    let rgba = capture(&mut renderer, &element, &tree, &node, &theme, size, zoom);
    save_snapshot("alertas-125.png", size, &rgba);
    let card_background = tone(&theme, Tone::Card).into_rgba8();
    let card_area = prior.intersection(&measured.viewport).unwrap();
    let left = (card_area.x * zoom) as usize;
    let right = ((card_area.x + card_area.width) * zoom) as usize;
    let top = (card_area.y * zoom) as usize;
    let bottom = ((card_area.y + card_area.height) * zoom) as usize;
    let stride = size.width as usize * 4;
    let painted_card_rows = (top..bottom).filter(|&y| {
        let row = &rgba[y * stride + left * 4..y * stride + right * 4];
        row.chunks_exact(4).filter(|pixel| *pixel == card_background).count() >= 100
    }).count();
    assert!(painted_card_rows >= 20, "earlier workflow card reserves a readable area: {painted_card_rows} drawn rows, previous {prior:?}, latest {last:?}");
    eprintln!("Alert history: {} messages, previous message {:.1} logical px tall, {painted_card_rows} visible card scanlines", state.messages.len(), prior.height);
}

#[test]
fn workflows_adaptive_card_renders_containers_colors_columns_and_facts() {
    let payload = serde_json::json!({
        "type": "AdaptiveCard",
        "version": "1.4",
        "body": [
            {
                "type": "Container",
                "style": "accent",
                "bleed": true,
                "items": [
                    {"type": "TextBlock", "text": "🔵 Renovação de Ciclo", "weight": "Bolder", "size": "Medium"},
                    {"type": "TextBlock", "text": "Cobrança de madrugada · 2026-11-30 · cron 04:00 UTC", "size": "Small", "isSubtle": true, "spacing": "None"}
                ]
            },
            {
                "type": "TextBlock",
                "text": "O que é isto: o resultado do 1º disparo de cada ciclo que venceu hoje. Mostra se o motor cobrou tudo que devia e como cada cobrança terminou.",
                "size": "Small",
                "isSubtle": true,
                "wrap": true
            },
            {
                "type": "TextBlock",
                "text": "INDICADORES",
                "size": "Small",
                "weight": "Bolder",
                "color": "Accent",
                "separator": true
            },
            {
                "type": "ColumnSet",
                "columns": [
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "99.5%", "size": "ExtraLarge", "weight": "Bolder", "color": "Good", "horizontalAlignment": "Center"},
                        {"type": "TextBlock", "text": "Saúde do motor", "size": "Small", "isSubtle": true, "horizontalAlignment": "Center", "spacing": "None"}
                    ]},
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "68.9%", "size": "ExtraLarge", "weight": "Bolder", "horizontalAlignment": "Center"},
                        {"type": "TextBlock", "text": "Sucesso de pagamento", "size": "Small", "isSubtle": true, "horizontalAlignment": "Center", "spacing": "None"}
                    ]}
                ]
            },
            {
                "type": "TextBlock",
                "text": "PROVISIONADAS: 185 · R$ 77.852,83",
                "size": "Small",
                "weight": "Bolder",
                "color": "Accent",
                "separator": true
            },
            {
                "type": "TextBlock",
                "text": "Desfecho dos ciclos renovados hoje (soma = provisionadas):",
                "size": "Small",
                "isSubtle": true,
                "spacing": "None"
            },
            {
                "type": "ColumnSet",
                "columns": [
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "104", "size": "ExtraLarge", "weight": "Bolder", "color": "Good", "horizontalAlignment": "Center"},
                        {"type": "TextBlock", "text": "Pagas", "size": "Small", "isSubtle": true, "horizontalAlignment": "Center", "spacing": "None"}
                    ]},
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "25", "size": "ExtraLarge", "weight": "Bolder", "horizontalAlignment": "Center"},
                        {"type": "TextBlock", "text": "Aguardando", "size": "Small", "isSubtle": true, "horizontalAlignment": "Center", "spacing": "None"}
                    ]},
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "47", "size": "ExtraLarge", "weight": "Bolder", "color": "Attention", "horizontalAlignment": "Center"},
                        {"type": "TextBlock", "text": "Falharam", "size": "Small", "isSubtle": true, "horizontalAlignment": "Center", "spacing": "None"}
                    ]},
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "1", "size": "ExtraLarge", "weight": "Bolder", "color": "Attention", "horizontalAlignment": "Center"},
                        {"type": "TextBlock", "text": "Falha técnica", "size": "Small", "isSubtle": true, "horizontalAlignment": "Center", "spacing": "None"}
                    ]}
                ]
            },
            {
                "type": "ColumnSet",
                "columns": [
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "✓ Entrou: **R$ 42.952,33**", "size": "Small", "color": "Good", "horizontalAlignment": "Center"}
                    ]},
                    {"type": "Column", "width": "stretch", "items": [
                        {"type": "TextBlock", "text": "✗ Em risco: **R$ 20.294,50**", "size": "Small", "color": "Attention", "horizontalAlignment": "Center"}
                    ]}
                ]
            },
            {
                "type": "TextBlock",
                "text": "(8 canceladas no dia, fora do desfecho)",
                "size": "Small",
                "isSubtle": true,
                "spacing": "Small"
            },
            {
                "type": "Container",
                "style": "attention",
                "items": [
                    {"type": "TextBlock", "text": "⚠️ 1 com falha técnica do motor: o ciclo de hoje não virou cobrança no PSP (G-SUB-409, VGAT-1080). Pode haver boleto de ciclo anterior ainda em aberto.", "weight": "Bolder", "size": "Small", "wrap": true}
                ]
            },
            {
                "type": "TextBlock",
                "text": "DAS QUE FALHARAM HOJE",
                "size": "Small",
                "weight": "Bolder",
                "color": "Accent",
                "separator": true
            },
            {
                "type": "TextBlock",
                "text": "Só cartão tem retry automático. Boleto/PIX não voltam pela escada.",
                "size": "Small",
                "isSubtle": true,
                "spacing": "None"
            },
            {
                "type": "FactSet",
                "facts": [
                    {"title": "Entram no retry de amanhã, 11:00 UTC (só CC)", "value": "42"},
                    {"title": "Esgotaram, mas voltam no próximo ciclo", "value": "5"},
                    {"title": "Esgotaram no ÚLTIMO ciclo (não voltam)", "value": "0"}
                ]
            },
            {
                "type": "TextBlock",
                "text": "RECUSAS POR CAUSA",
                "size": "Small",
                "weight": "Bolder",
                "color": "Accent",
                "separator": true
            },
            {
                "type": "TextBlock",
                "text": "• 18x · 1016 · Saldo insuficiente\n• 9x · 1007 · Bloqueado/restrito\n• 7x · 2000 · Não autorizado\n• 3x · 5000\n• 3x · 9200 · Erro PSP irreversível\n• 2x · 1040",
                "size": "Small",
                "wrap": true
            },
            {
                "type": "TextBlock",
                "text": "Gerado em 30/11 05:01 UTC · fonte Motor+GW2 PRD",
                "size": "Small",
                "isSubtle": true,
                "horizontalAlignment": "Right",
                "separator": true
            },
            {
                "type": "TextBlock",
                "text": "Pedro Rago Da Silva used a Workflow template to send this card. [Get template](https://example.com/template)",
                "size": "Small",
                "isSubtle": true,
                "separator": true
            }
        ],
        "actions": [
            {
                "type": "Action.OpenUrl",
                "title": "📄 Ver lista completa (Confluence)",
                "url": "https://example.com/confluence"
            }
        ]
    });
    let html = format!(
        r#"<attachment contenttype="application/vnd.microsoft.card.adaptive">{payload}</attachment>"#
    );
    let doc = message_body::Document::from_html(&html).unwrap();
    let prefs = preferences::Preferences {
        appearance: preferences::Appearance::Dark,
        message_size: 14,
        ..preferences::Preferences::default()
    };
    let theme = teams_theme(prefs.appearance);
    let media = images::MediaCache::default();
    let mut element: Element<'_, AppMessage> = container(message_body::view_with_media(
        Some(&doc), "", &prefs, &theme, false, &media, 540.0, None,
    ))
    .width(560.0)
    .padding(16)
    .into();
    let mut renderer = headless_renderer();
    let mut tree = Tree::new(element.as_widget());
    let size = Size::new(560, 960);
    let limits = layout::Limits::new(Size::ZERO, Size::new(size.width as f32, size.height as f32));
    let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let rgba = capture(&mut renderer, &element, &tree, &node, &theme, size, 1.0);
    save_snapshot("workflow-card.png", size, &rgba);

    let navy = appearance::rgb(0x071c3a).into_rgba8();
    let crimson = appearance::rgb(0x541319).into_rgba8();
    let navy_pixels = rgba.chunks_exact(4).filter(|px| *px == navy).count();
    let crimson_pixels = rgba.chunks_exact(4).filter(|px| *px == crimson).count();
    assert!(navy_pixels > 5_000, "accent bleed header should paint navy background: {navy_pixels}");
    assert!(crimson_pixels > 5_000, "attention container should paint crimson background: {crimson_pixels}");
}

#[test]
fn incoming_call_toast_stays_compact_in_bottom_right() {
    let mut state = TeamsApp::from_client_id(String::new());
    state.preferences.appearance = preferences::Appearance::Dark;
    state.incoming_call_notices.push_back(IncomingCallNotice {
        id: "call-toast-1".into(),
        caller_id: None,
        caller_name: "Andre Henrique Dos Santos Moura".into(),
        is_video: false,
        alert_visible: true,
    });
    let theme = teams_theme(state.preferences.appearance);
    let size = Size::new(900, 600);
    let mut element = state.incoming_call_banners_view(Size::new(size.width as f32, size.height as f32));
    let mut renderer = headless_renderer();
    let mut tree = Tree::new(element.as_widget());
    let limits = layout::Limits::new(Size::ZERO, Size::new(size.width as f32, size.height as f32));
    let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let toast_bounds = node.children()[0].bounds();
    assert!(
        toast_bounds.height > 90.0 && toast_bounds.height < 210.0,
        "incoming call toast must stay compact, got height={}",
        toast_bounds.height
    );
    assert!(
        toast_bounds.y > 350.0,
        "incoming call toast should anchor in the bottom-right corner, got y={}",
        toast_bounds.y
    );
    let rgba = capture(&mut renderer, &element, &tree, &node, &theme, size, 1.0);
    save_snapshot("incoming-call-toast.png", size, &rgba);
}
