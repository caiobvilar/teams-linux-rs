//! System tray icon (StatusNotifierItem), so the app stays reachable after its
//! window is closed.

use crate::i18n::tr;
use futures::channel::mpsc::{self, UnboundedSender};
use ksni::TrayMethods;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Show,
    Quit,
    /// Whether some panel is able to show the icon.
    Available(bool),
}

struct Tray {
    events: UnboundedSender<Event>,
    offline: Arc<AtomicBool>,
}

impl Tray {
    fn send(&self, event: Event) {
        let _ = self.events.unbounded_send(event);
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        crate::APP_ID.into()
    }
    fn title(&self) -> String {
        "Teams Linux".into()
    }
    fn category(&self) -> ksni::Category {
        ksni::Category::Communications
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![ksni::Icon {
            width: 256,
            height: 256,
            data: argb(include_bytes!("../assets/teams-linux-rs.rgba")),
        }]
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Event::Show);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: tr("Open Teams Linux").into(),
                activate: Box::new(|tray: &mut Self| tray.send(Event::Show)),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: tr("Quit").into(),
                activate: Box::new(|tray: &mut Self| tray.send(Event::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
    fn watcher_online(&self) {
        self.offline.store(false, Ordering::Release);
        self.send(Event::Available(true));
    }
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.offline.store(true, Ordering::Release);
        self.send(Event::Available(false));
        true // keep waiting for a panel to come back
    }
}

/// StatusNotifierItem pixmaps are ARGB; the bundled icon is RGBA.
fn argb(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4)
        .flat_map(|pixel| [pixel[3], pixel[0], pixel[1], pixel[2]])
        .collect()
}

/// Shows the icon for as long as the returned stream is alive.
pub fn events() -> impl futures::Stream<Item = Event> {
    let (events, receiver) = mpsc::unbounded();
    let (alive, dropped) = tokio::sync::oneshot::channel::<()>();
    let _ = std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                let offline = Arc::new(AtomicBool::new(false));
                let tray = Tray {
                    events: events.clone(),
                    offline: offline.clone(),
                };
                let spawned = tray
                    // A sandbox may not own the per-process bus name.
                    .disable_dbus_name(Path::new("/.flatpak-info").exists())
                    // The panel can start after the app, for example at login.
                    .assume_sni_available(true)
                    .spawn()
                    .await;
                let Ok(handle) = spawned else {
                    let _ = events.unbounded_send(Event::Available(false));
                    return;
                };
                if !offline.load(Ordering::Acquire) {
                    let _ = events.unbounded_send(Event::Available(true));
                }
                let _ = dropped.await;
                handle.shutdown().await;
            });
        });
    futures::stream::unfold((receiver, alive), |(mut receiver, alive)| async {
        use futures::StreamExt;
        match receiver.next().await {
            Some(event) => Some((event, (receiver, alive))),
            // No tray service: stay quiet instead of restarting it.
            None => std::future::pending().await,
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn pixmap_moves_alpha_in_front() {
        assert_eq!(
            super::argb(&[1, 2, 3, 4, 5, 6, 7, 8]),
            [4, 1, 2, 3, 8, 5, 6, 7]
        );
    }
}
