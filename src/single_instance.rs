//! One running copy per session. The first launch owns the application name on
//! the session bus; later launches ask it to come forward, hand it any meeting
//! link and exit.

use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use std::{
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}},
    time::Duration,
};
use zbus::fdo::{RequestNameFlags, RequestNameReply};

const OBJECT_PATH: &str = "/io/github/gutopardini/TeamsLinux";
const TIMEOUT: Duration = Duration::from_secs(3);

/// A later launch, with the link it was given.
pub type Activation = Option<String>;

static ACTIVATIONS: OnceLock<Mutex<Option<UnboundedReceiver<Activation>>>> = OnceLock::new();
static CLOSING: OnceLock<Arc<AtomicBool>> = OnceLock::new();

struct Application {
    activations: UnboundedSender<Activation>,
    closing: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.freedesktop.Application")]
impl Application {
    fn activate(&self, _platform_data: PlatformData) -> zbus::fdo::Result<()> {
        self.forward(None)
    }

    fn open(&self, uris: Vec<String>, _platform_data: PlatformData) -> zbus::fdo::Result<()> {
        self.forward(uris.into_iter().next())
    }
}

type PlatformData = std::collections::HashMap<String, zbus::zvariant::OwnedValue>;

impl Application {
    fn forward(&self, activation: Activation) -> zbus::fdo::Result<()> {
        // A copy that is shutting down must not swallow the new launch.
        if self.closing.load(Ordering::Acquire) {
            return Err(zbus::fdo::Error::Failed("closing".into()));
        }
        self.activations
            .unbounded_send(activation)
            .map_err(|_| zbus::fdo::Error::Failed("closing".into()))
    }
}

enum Claim {
    /// This is the only copy. The connection holds the name while it lives.
    Primary(zbus::Connection, UnboundedReceiver<Activation>, Arc<AtomicBool>),
    /// A running copy accepted the activation.
    Forwarded,
}

async fn claim(address: Option<&str>, link: Option<&str>) -> zbus::Result<Claim> {
    let (activations, receiver) = mpsc::unbounded();
    let closing = Arc::new(AtomicBool::new(false));
    let builder = match address {
        Some(address) => zbus::connection::Builder::address(address)?,
        None => zbus::connection::Builder::session()?,
    };
    // The object is served before the name is requested, so no call is lost.
    let connection = builder
        .serve_at(OBJECT_PATH, Application { activations, closing: closing.clone() })?
        .build()
        .await?;
    match connection
        .request_name_with_flags(crate::APP_ID, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner) => Ok(Claim::Primary(connection, receiver, closing)),
        Ok(_) | Err(zbus::Error::NameTaken) => {
            let platform_data = std::collections::HashMap::<&str, zbus::zvariant::Value>::new();
            let (target, interface) = (Some(crate::APP_ID), Some("org.freedesktop.Application"));
            match link {
                Some(link) => connection
                    .call_method(target, OBJECT_PATH, interface, "Open", &(vec![link], platform_data))
                    .await?,
                None => connection
                    .call_method(target, OBJECT_PATH, interface, "Activate", &(platform_data,))
                    .await?,
            };
            Ok(Claim::Forwarded)
        }
        Err(error) => Err(error),
    }
}

/// Returns `false` when a running copy took over and this process should exit.
/// Without a usable session bus the app starts as before.
pub fn acquire(link: Option<String>) -> bool {
    let (result, answer) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("single-instance".into()).spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        runtime.block_on(async move {
            match tokio::time::timeout(TIMEOUT, claim(None, link.as_deref())).await {
                Ok(Ok(Claim::Primary(connection, receiver, closing))) => {
                    let _ = ACTIVATIONS.set(Mutex::new(Some(receiver)));
                    let _ = CLOSING.set(closing);
                    let _ = result.send(true);
                    // Keep the runtime and the connection serving until exit.
                    let _connection = connection;
                    std::future::pending::<()>().await;
                }
                Ok(Ok(Claim::Forwarded)) => { let _ = result.send(false); }
                _ => { let _ = result.send(true); }
            }
        });
    });
    spawned.is_err() || answer.recv().unwrap_or(true)
}

/// Later launches stop being forwarded to this process.
pub fn closing() {
    if let Some(closing) = CLOSING.get() {
        closing.store(true, Ordering::Release);
    }
}

/// One item for every later launch of the app.
pub fn activations() -> impl futures::Stream<Item = Activation> {
    let receiver = ACTIVATIONS.get().and_then(|slot| slot.lock().ok()?.take());
    futures::stream::unfold(receiver, |receiver| async {
        use futures::StreamExt;
        let Some(mut receiver) = receiver else { return std::future::pending().await };
        receiver.next().await.map(|activation| (activation, Some(receiver)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::{io::{BufRead, BufReader}, process::{Child, Command, Stdio}};

    struct Bus(Child, String);
    impl Bus {
        fn new() -> Self {
            let mut child = Command::new("dbus-daemon").args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("private D-Bus daemon");
            let mut address = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
            Self(child, address.trim().into())
        }
    }
    impl Drop for Bus {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }

    #[test]
    fn second_launch_activates_the_first_unless_it_is_closing() {
        let bus = Bus::new();
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let Claim::Primary(first, mut activations, closing) = claim(Some(&bus.1), None).await.unwrap()
                else { panic!("the first launch must own the name") };

            assert!(matches!(claim(Some(&bus.1), None).await.unwrap(), Claim::Forwarded));
            assert_eq!(activations.next().await, Some(None));
            let link = "https://teams.microsoft.com/meet/123456?p=fixture";
            assert!(matches!(claim(Some(&bus.1), Some(link)).await.unwrap(), Claim::Forwarded));
            assert_eq!(activations.next().await, Some(Some(link.to_owned())));

            closing.store(true, Ordering::Release);
            assert!(claim(Some(&bus.1), None).await.is_err());

            first.close().await.unwrap();
            assert!(matches!(claim(Some(&bus.1), None).await.unwrap(), Claim::Primary(..)));
        });
    }
}
