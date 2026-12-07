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
        signal: call_join::IncomingCallSignal::default(),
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

#[test]
fn composer_multiline_selection_supports_out_of_bounds_drag_autoscroll_shift_click_and_word_drag() {
    let sample = concat!(
        "Kaleo, tudo bem? Tenho 3 casos de cliente que saíram da investigação da VGAT-1248 (cobrança indevida do motor) e que precisam de uma decisão de atendimento: manter ou cancelar a assinatura.\n",
        "\n",
        "  Contexto: os 3 contratos foram cancelados automaticamente no back por causa de um estorno, pela regra antiga, em que qualquer estorno cancelava o contrato (corrigida na VGAT-1181). Nenhum dos clientes pediu cancelamento. Só que a assinatura\n",
        "  continuou ativa no motor, então o contrato aparece cancelado no back e a assinatura ainda pode cobrar.\n",
        "\n",
        "  1) CHC 170176 – assinatura voo_REZ56yoT\n",
        "  - Estornou a 2ª parcela em 24/08 (motivo: comprou errado). As cobranças de 22/09, 22/10 e 22/11 foram recusadas.\n",
        "  - O motor tenta cobrar de novo em 22/12. Precisa de decisão ANTES de 22/12.\n",
        "\n",
        "  2) CHC 131889 – assinatura voo_RrVtQA6y\n",
        "  - Pagou 10 das 12 parcelas. Os 2 estornos (03/09 e 03/11) foram de cobrança em dobro, ou seja, o cliente não pediu para sair.\n",
        "  - Hoje está travada no motor, sem cobrança.\n",
        "  - Tudo indica que deveria continuar ativa, mas vale confirmar com o cliente.\n",
        "\n",
        "  3) CHC 45051 – assinatura voo_lFUlPMVW (anual)\n",
        "  - A renovação de 2025 foi estornada como cobrança em dobro e a de 2026 como comprou errado.\n",
        "  - Próxima tentativa só em 17/06/2027, então não é urgente."
    );
    let mut renderer = headless_renderer();
    let mut state = TeamsApp::from_client_id(String::new());
    state.preferences.appearance = preferences::Appearance::Dark;
    state.preferences.message_size = 16;
    state.draft = sample.to_owned();
    state.composer_content = crate::composer_decorations::Content::with_text(sample);
    let theme = teams_theme(state.preferences.appearance);

    let size = Size::new(1280, 720);
    let mut tree = Tree::empty();
    let dispatch = |state: &mut TeamsApp,
                    tree: &mut Tree,
                    renderer: &iced::Renderer,
                    event: Option<(iced::Event, mouse::Cursor)>|
     -> Rectangle {
        let mut element = view_impl(state);
        tree.diff(element.as_widget());
        let limits = layout::Limits::new(Size::ZERO, Size::new(size.width as f32, size.height as f32));
        let node = element.as_widget_mut().layout(tree, renderer, &limits);
        let viewport = Rectangle::with_size(Size::new(size.width as f32, size.height as f32));
        let mut messages = Vec::new();
        if let Some((ev, cur)) = event {
            let mut shell = iced::advanced::Shell::new(&mut messages);
            element.as_widget_mut().update(
                tree,
                &ev,
                Layout::new(&node),
                cur,
                renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &viewport,
            );
        }
        #[derive(Default)]
        struct FindEditor(Option<Rectangle>);
        impl Operation for FindEditor {
            fn focusable(
                &mut self,
                id: Option<&widget::Id>,
                bounds: Rectangle,
                _: &mut dyn widget::operation::Focusable,
            ) {
                if id == Some(&widget::Id::new(composer_frame::RICH_EDITOR)) {
                    self.0 = Some(bounds);
                }
            }
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                visit(self);
            }
        }
        let mut finder = FindEditor::default();
        element.as_widget_mut().operate(tree, Layout::new(&node), renderer, &mut finder);
        drop(element);
        for message in messages {
            let _ = update(state, message);
        }
        finder.0.expect("rich editor bounds")
    };

    let bounds = dispatch(&mut state, &mut tree, &renderer, None);

    // 1) Click in line 0 and drag LEFT outside editor bounds: must select all the way to column 0.
    let start_pt = iced::Point::new(bounds.x + 115.0, bounds.y + 20.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(start_pt),
        )),
    );
    let far_left = iced::Point::new(bounds.x - 45.0, bounds.y + 20.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::CursorMoved { position: far_left }),
            mouse::Cursor::Available(far_left),
        )),
    );
    let left_sel = state.composer_content.selection().unwrap_or_default();
    assert!(
        left_sel.starts_with("Kaleo"),
        "dragging past the left edge must select to column 0, got: {left_sel:?}"
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(far_left),
        )),
    );

    // 2) Clicking near the previous drag origin right after a drag must NOT falsely trigger double-click!
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(start_pt),
        )),
    );
    assert!(
        state.composer_content.selection().is_none(),
        "single click after a drag must clear selection rather than double-clicking, got: {:?}",
        state.composer_content.selection()
    );

    // 3) Drag BELOW editor bounds and pump RedrawRequested: must auto-scroll all the way into section 3)!
    let far_below = iced::Point::new(bounds.x + 320.0, bounds.y + bounds.height + 90.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::CursorMoved { position: far_below }),
            mouse::Cursor::Available(far_below),
        )),
    );
    let mut now = iced::time::Instant::now();
    for _ in 0..16 {
        now += std::time::Duration::from_millis(60);
        dispatch(
            &mut state,
            &mut tree,
            &renderer,
            Some((
                iced::Event::Window(iced::window::Event::RedrawRequested(now)),
                mouse::Cursor::Available(far_below),
            )),
        );
    }
    let autoscroll_sel = state.composer_content.selection().unwrap_or_default();
    assert!(
        autoscroll_sel.contains("CHC 45051"),
        "dragging below the editor must auto-scroll into off-screen bottom lines, got: {autoscroll_sel:?}"
    );

    // Snapshot with scrolled multi-paragraph selection + scrollbar!
    {
        let mut element = view_impl(&state);
        tree.diff(element.as_widget());
        let limits = layout::Limits::new(Size::ZERO, Size::new(size.width as f32, size.height as f32));
        let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let rgba = capture(&mut renderer, &element, &tree, &node, &theme, size, 1.0);
        save_snapshot("composer-selection-after.png", size, &rgba);
    }

    // Release and drag UPWARD from section 3 above the top edge: must auto-scroll back to line 0!
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(far_below),
        )),
    );
    let bottom_pt = iced::Point::new(bounds.x + 150.0, bounds.y + bounds.height - 24.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(bottom_pt),
        )),
    );
    let far_above = iced::Point::new(bounds.x + 10.0, bounds.y - 90.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::CursorMoved { position: far_above }),
            mouse::Cursor::Available(far_above),
        )),
    );
    for _ in 0..16 {
        now += std::time::Duration::from_millis(60);
        dispatch(
            &mut state,
            &mut tree,
            &renderer,
            Some((
                iced::Event::Window(iced::window::Event::RedrawRequested(now)),
                mouse::Cursor::Available(far_above),
            )),
        );
    }
    let up_sel = state.composer_content.selection().unwrap_or_default();
    assert!(
        up_sel.contains("Kaleo, tudo bem?"),
        "dragging above the top edge must auto-scroll back up to line 0, got: {up_sel:?}"
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(far_above),
        )),
    );

    // 4) Shift + Click extends selection from anchor across scrolled lines!
    let anchor_pt = iced::Point::new(bounds.x + 14.0, bounds.y + 20.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(anchor_pt),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(anchor_pt),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::SHIFT,
            )),
            mouse::Cursor::Available(anchor_pt),
        )),
    );
    let shift_target = iced::Point::new(bounds.x + 260.0, bounds.y + 104.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(shift_target),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(shift_target),
        )),
    );
    let shift_sel = state.composer_content.selection().unwrap_or_default();
    assert!(
        shift_sel.starts_with("Kaleo") && shift_sel.contains("Contexto:"),
        "Shift+Click must extend selection across paragraphs, got: {shift_sel:?}"
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::empty(),
            )),
            mouse::Cursor::Available(shift_target),
        )),
    );

    // 5) Double-click selects exact single word (and populates draft_selection), and dragging extends by word!
    let word_pt = iced::Point::new(bounds.x + 68.0, bounds.y + 20.0); // over "tudo"
    for _ in 0..2 {
        dispatch(
            &mut state,
            &mut tree,
            &renderer,
            Some((
                iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                mouse::Cursor::Available(word_pt),
            )),
        );
        dispatch(
            &mut state,
            &mut tree,
            &renderer,
            Some((
                iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                mouse::Cursor::Available(word_pt),
            )),
        );
    }
    assert_eq!(
        state.composer_content.selection().as_deref(),
        Some("tudo"),
        "double-clicking 'tudo' must select only 'tudo'"
    );
    assert!(
        state.draft_selection.is_some(),
        "double-click must populate draft_selection for formatting toolbar"
    );

    // Double-click + drag across "tudo bem" (without releasing 2nd click)
    let word_start = iced::Point::new(bounds.x + 68.0, bounds.y + 20.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(word_start),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(word_start),
        )),
    );
    // Use a fresh point on "Tenho" so click count resets cleanly to 1 -> 2
    let tenho_pt = iced::Point::new(bounds.x + 150.0, bounds.y + 20.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(tenho_pt),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(tenho_pt),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(tenho_pt),
        )),
    );
    let drag_word_pt = iced::Point::new(bounds.x + 215.0, bounds.y + 20.0); // mid "casos"
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::CursorMoved { position: drag_word_pt }),
            mouse::Cursor::Available(drag_word_pt),
        )),
    );
    let word_drag_sel = state.composer_content.selection().unwrap_or_default();
    assert_eq!(
        word_drag_sel, "Tenho 3 casos",
        "double-click + drag must extend cleanly by whole words"
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(drag_word_pt),
        )),
    );

    // 6) Capture top-of-document multi-paragraph selection (including empty-line pill!)
    let p1_start = iced::Point::new(bounds.x + 14.0, bounds.y + 20.0);
    let p2_mid = iced::Point::new(bounds.x + 300.0, bounds.y + 124.0);
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(p1_start),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::CursorMoved { position: p2_mid }),
            mouse::Cursor::Available(p2_mid),
        )),
    );
    dispatch(
        &mut state,
        &mut tree,
        &renderer,
        Some((
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(p2_mid),
        )),
    );
    {
        let mut element = view_impl(&state);
        tree.diff(element.as_widget());
        let limits = layout::Limits::new(Size::ZERO, Size::new(size.width as f32, size.height as f32));
        let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let rgba = capture(&mut renderer, &element, &tree, &node, &theme, size, 1.0);
        save_snapshot("composer-selection-top-after.png", size, &rgba);
    }
}

#[test]
fn holding_backspace_across_line_break_continues_deleting_to_empty() {
    use iced::keyboard::{self, Key, Location, Modifiers, key::{Code, Named, Physical}};

    let renderer = headless_renderer();
    let mut state = TeamsApp::from_client_id(String::new());
    state.demo_mode = true;
    state.drafts_loaded = true;
    state.preferences.enter_sends = true;
    let size = Size::new(1024, 720);
    let viewport = Rectangle::with_size(Size::new(size.width as f32, size.height as f32));
    let limits = layout::Limits::new(Size::ZERO, Size::new(size.width as f32, size.height as f32));
    let mut tree = Tree::empty();

    let send_key = |state: &mut TeamsApp, tree: &mut Tree, key: Key, physical: Code, text: Option<&str>, repeat: bool| {
        let mut messages = Vec::new();
        {
            let mut element = view_impl(state);
            tree.diff(element.as_widget());
            let node = element.as_widget_mut().layout(tree, &renderer, &limits);
            let mut shell = iced::advanced::Shell::new(&mut messages);
            let event = iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: Physical::Code(physical),
                location: Location::Standard,
                modifiers: Modifiers::empty(),
                text: text.map(Into::into),
                repeat,
            });
            element.as_widget_mut().update(
                tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &viewport,
            );
        }
        for message in messages {
            let was_editor = state.composer_uses_editor();
            let task = update(state, message);
            let now_editor = state.composer_uses_editor();
            if was_editor != now_editor {
                assert!(
                    task.units() > 0,
                    "editor mode transition ({was_editor} -> {now_editor}) must schedule focus restoration"
                );
                let mut next_el = view_impl(state);
                tree.diff(next_el.as_widget());
                let next_node = next_el.as_widget_mut().layout(tree, &renderer, &limits);
                let next_layout = Layout::new(&next_node);
                if now_editor {
                    let mut op = widget::operation::focusable::focus(widget::Id::new(composer_frame::RICH_EDITOR));
                    next_el.as_widget_mut().operate(tree, next_layout, &renderer, &mut op);
                } else {
                    let mut focus_op = widget::operation::focusable::focus(widget::Id::new(composer_frame::TEXT_INPUT));
                    next_el.as_widget_mut().operate(tree, next_layout, &renderer, &mut focus_op);
                    let pos = state.mention_composer.caret;
                    let mut sel_op = widget::operation::text_input::select_range(
                        widget::Id::new(composer_frame::TEXT_INPUT),
                        pos,
                        pos,
                    );
                    next_el.as_widget_mut().operate(tree, next_layout, &renderer, &mut sel_op);
                }
            }
        }
    };

    // Start with "linha 1", break line with Shift+Enter, type "linha 2".
    let _ = update(&mut state, AppMessage::DraftChanged("linha 1".into()));
    let _ = update(&mut state, AppMessage::ComposerLineBreak(Some((7, 7))));
    assert!(state.composer_uses_editor());
    {
        let mut element = view_impl(&state);
        tree.diff(element.as_widget());
        let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let mut op = widget::operation::focusable::focus(widget::Id::new(composer_frame::RICH_EDITOR));
        element.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut op);
    }
    for ch in "linha 2".chars() {
        let s = ch.to_string();
        send_key(&mut state, &mut tree, Key::Character(s.clone().into()), Code::KeyA, Some(&s), false);
    }
    assert_eq!(state.draft, "linha 1\nlinha 2");

    // Hold Backspace continuously across "linha 2", "\n", and "linha 1" all the way to empty.
    for step in 0..15 {
        send_key(&mut state, &mut tree, Key::Named(Named::Backspace), Code::Backspace, None, step > 0);
    }
    assert_eq!(state.draft, "", "held Backspace must continue past the deleted newline to empty");
    assert!(!state.composer_uses_editor());

    // Immediately typing without clicking must still go into the focused plain input.
    send_key(&mut state, &mut tree, Key::Character("x".into()), Code::KeyX, Some("x"), false);
    assert_eq!(state.draft, "x");
}

#[test]
fn jira_adaptive_card_preserves_metadata_columns_icons_and_right_notify_action() {
    let payload = serde_json::json!({
        "type": "AdaptiveCard",
        "version": "1.2",
        "body": [
            {
                "type": "ColumnSet",
                "columns": [
                    {
                        "type": "Column",
                        "width": "36px",
                        "verticalContentAlignment": "Center",
                        "items": [
                            {"type": "Image", "url": "https://example.atlassian.net/images/icons/issuetypes/bug.png", "altText": "Bug"}
                        ]
                    },
                    {
                        "type": "Column",
                        "width": "stretch",
                        "items": [
                            {"type": "TextBlock", "text": "[DEMO-101: [App] Exemplo de tarefa fictícia com título longo para validar quebra de linha](https://example.atlassian.net/browse/DEMO-101)", "wrap": true},
                            {"type": "TextBlock", "text": "Unassigned", "isSubtle": true, "spacing": "None"}
                        ]
                    }
                ]
            },
            {
                "type": "ColumnSet",
                "columns": [
                    {
                        "type": "Column",
                        "width": "18px",
                        "verticalContentAlignment": "Center",
                        "items": [
                            {"type": "Image", "url": "https://jira-teams.example/icons/priority.png", "altText": "Priority"}
                        ]
                    },
                    {
                        "type": "Column",
                        "items": [
                            {"type": "TextBlock", "text": "**Medium**"}
                        ]
                    },
                    {
                        "type": "Column",
                        "items": [
                            {"type": "TextBlock", "text": "|"}
                        ]
                    },
                    {
                        "type": "Column",
                        "items": [
                            {"type": "TextBlock", "text": "**BACKLOG**"}
                        ]
                    }
                ]
            },
            {
                "type": "ColumnSet",
                "columns": [
                    {
                        "type": "Column",
                        "width": "auto",
                        "items": [
                            {
                                "type": "ActionSet",
                                "actions": [
                                    {"type": "Action.Submit", "title": "Comment", "style": "positive"},
                                    {"type": "Action.Submit", "title": "Edit"}
                                ]
                            }
                        ]
                    },
                    {
                        "type": "Column",
                        "width": "stretch",
                        "items": [
                            {
                                "type": "ActionSet",
                                "horizontalAlignment": "Right",
                                "actions": [
                                    {"type": "Action.Submit", "title": "Notify", "iconUrl": "https://example.com/bell.png"}
                                ]
                            }
                        ]
                    }
                ]
            }
        ]
    });
    let html = format!(
        r#"<p><a href="https://example.atlassian.net/browse/DEMO-101">https://example.atlassian.net/browse/DEMO-101</a> - Atualização de exemplo</p><attachment contenttype="application/vnd.microsoft.card.adaptive">{payload}</attachment>"#
    );
    let doc = message_body::Document::from_html(&html).unwrap();

    // 1. Render just the card at 540px and inspect layout height + pixels.
    let prefs = preferences::Preferences {
        appearance: preferences::Appearance::Dark,
        message_size: 14,
        ..preferences::Preferences::default()
    };
    let theme = teams_theme(prefs.appearance);
    let media = images::MediaCache::default();
    let mut element: Element<'_, AppMessage> = container(message_body::view_with_media(
        Some(&doc),
        "",
        &prefs,
        &theme,
        false,
        &media,
        540.0,
        None,
    ))
    .padding(16)
    .into();
    let mut renderer = headless_renderer();
    let mut tree = Tree::new(element.as_widget());
    let size = Size::new(620, 420);
    let limits = layout::Limits::new(Size::ZERO, Size::new(size.width as f32, size.height as f32));
    let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let total_height = node.bounds().height;
    let rgba = capture(&mut renderer, &element, &tree, &node, &theme, size, 1.0);
    save_snapshot("jira-card.png", size, &rgba);

    // Compact Jira card with link header + title + Unassigned + Medium|BACKLOG + actions
    // must NOT inflate into a 350px+ tall card from zero-width wrapped text columns.
    assert!(
        total_height < 280.0,
        "Jira adaptive card should stay compact without zero-width wrapped text, got height={total_height:.1}"
    );

    // Count pixels in the right half of the bottom action row (where "🔔 Notify" sits):
    // Notify button has a bordered outline + bright label in x=[420..550].
    let stride = size.width as usize * 4;
    let card_bg = appearance::rgb(0x292929).into_rgba8();
    let bottom_y = (total_height as usize).min(size.height as usize).saturating_sub(60);
    let bottom_end = (total_height as usize).min(size.height as usize).saturating_sub(18);
    let right_action_pixels = (bottom_y..bottom_end)
        .flat_map(|y| {
            let row = &rgba[y * stride..y * stride + stride];
            (410..550).filter(move |&x| {
                let px = &row[x * 4..x * 4 + 4];
                px[0].abs_diff(card_bg[0]) > 24
                    || px[1].abs_diff(card_bg[1]) > 24
                    || px[2].abs_diff(card_bg[2]) > 24
            })
        })
        .count();
    assert!(
        right_action_pixels > 150,
        "Right-aligned Notify action button must be visible inside the card, got only {right_action_pixels} painted pixels"
    );

    // Red bug icon should paint a square (>= 24x24px) rather than a skinny vertical sliver,
    // and amber priority icon should paint orange/amber pixels instead of a blue J badge.
    let red_bug = appearance::rgb(0xe2483d).into_rgba8();
    let red_pixels = rgba.chunks_exact(4).filter(|px| *px == red_bug).count();
    assert!(
        red_pixels >= 400,
        "Issue icon should be a full square badge, got only {red_pixels} red pixels"
    );
    let amber = appearance::rgb(0xe97f33).into_rgba8();
    let amber_pixels = rgba.chunks_exact(4).filter(|px| *px == amber).count();
    assert!(
        amber_pixels >= 20,
        "Medium priority icon should render amber '=' bars, got {amber_pixels} amber pixels"
    );

    // 2. Also verify the explicit width:"auto" metadata + stretch/auto ActionSet variant
    // inside a full wide chat message bubble (1280px window): the outer bubble must hug
    // the 540px card instead of stretching to 976px, and Medium/BACKLOG/Notify must not collapse.
    let auto_payload = serde_json::json!({
        "type": "AdaptiveCard",
        "version": "1.2",
        "body": [
            {
                "type": "ColumnSet",
                "columns": [
                    {
                        "type": "Column",
                        "width": "auto",
                        "items": [{"type": "Image", "url": "https://example.atlassian.net/bug.png", "altText": "Bug"}]
                    },
                    {
                        "type": "Column",
                        "width": "stretch",
                        "items": [
                            {"type": "TextBlock", "text": "[DEMO-102: Exemplo fictício de cartão de tarefa](https://example.atlassian.net/browse/DEMO-102)", "wrap": true},
                            {"type": "TextBlock", "text": "Unassigned", "isSubtle": true, "spacing": "None"}
                        ]
                    }
                ]
            },
            {
                "type": "ColumnSet",
                "columns": [
                    {"type": "Column", "width": "auto", "items": [{"type": "Image", "url": "https://jira-teams.example/p.png"}]},
                    {"type": "Column", "width": "auto", "items": [{"type": "TextBlock", "text": "**Medium**"}]},
                    {"type": "Column", "width": "auto", "items": [{"type": "TextBlock", "text": "|"}]},
                    {"type": "Column", "width": "auto", "items": [{"type": "TextBlock", "text": "**BACKLOG**"}]}
                ]
            },
            {
                "type": "ColumnSet",
                "columns": [
                    {
                        "type": "Column",
                        "width": "stretch",
                        "items": [{
                            "type": "ActionSet",
                            "actions": [
                                {"type": "Action.Submit", "title": "Comment", "style": "positive"},
                                {"type": "Action.Submit", "title": "Edit"}
                            ]
                        }]
                    },
                    {
                        "type": "Column",
                        "width": "auto",
                        "items": [{
                            "type": "ActionSet",
                            "actions": [
                                {"type": "Action.Submit", "title": "Notify", "iconUrl": "https://example.com/bell.png"}
                            ]
                        }]
                    }
                ]
            }
        ]
    });
    let auto_html = format!(
        r#"<p><a href="https://example.atlassian.net/browse/DEMO-102">https://example.atlassian.net/browse/DEMO-102</a> - Atualização de exemplo</p><attachment contenttype="application/vnd.microsoft.card.adaptive">{auto_payload}</attachment>"#
    );
    let auto_doc = message_body::Document::from_html(&auto_html).unwrap();
    let mut state = TeamsApp::from_client_id(String::new());
    state.preferences.appearance = preferences::Appearance::Dark;
    state.preferences.message_size = 14;
    state.selected_chat = Some("chat:jira".into());
    state.messages = vec![GraphMessage {
        id: "jira-auto-1".into(),
        author: "Teste Jira".into(),
        time: "14:59".into(),
        body: auto_doc.clipboard_payload().text,
        rich: Some(std::sync::Arc::new(auto_doc)),
        ..Default::default()
    }];
    let wide = Size::new(1280, 520);
    let mut chat_el = state.history_view(
        &state.messages,
        false,
        false,
        wide.width as f32,
        false,
        false,
        None,
    );
    let mut chat_tree = Tree::new(chat_el.as_widget());
    let chat_limits = layout::Limits::new(Size::ZERO, Size::new(wide.width as f32, wide.height as f32));
    let chat_node = chat_el.as_widget_mut().layout(&mut chat_tree, &renderer, &chat_limits);
    let chat_rgba = capture(&mut renderer, &chat_el, &chat_tree, &chat_node, &theme, wide, 1.0);
    save_snapshot("jira-card-bubble.png", wide, &chat_rgba);

    // In a 1280px wide chat pane, the incoming bubble (Tone::Incoming = #292929) around
    // a 540px Jira card + short link must stay snug (no wide empty bubble past x=700).
    let incoming_bg = appearance::rgb(0x292929).into_rgba8();
    let wide_stride = wide.width as usize * 4;
    let max_bubble_x = (0..wide.height as usize)
        .flat_map(|y| {
            let row = &chat_rgba[y * wide_stride..y * wide_stride + wide_stride];
            (0..wide.width as usize)
                .filter(move |&x| row[x * 4..x * 4 + 4] == incoming_bg)
        })
        .max()
        .unwrap_or(0);
    assert!(
        max_bubble_x < 700,
        "Jira message bubble should hug the 540px card instead of stretching across the 1280px pane, got max_bubble_x={max_bubble_x}"
    );
}
