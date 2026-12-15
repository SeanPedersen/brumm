//! `org.freedesktop.Notifications` over the session bus (zbus, no libnotify). A chat keeps one
//! notification that each new message replaces; a click ("default" action) opens that chat.

use std::collections::HashMap;

use brumm_core::api::ConversationId;
use n0_future::StreamExt;
use tokio::sync::mpsc;
use zbus::zvariant::Value;

use super::{Click, OnClick};
use crate::desktop::daemon::alerts::{Alert, AlertChange, AlertKey};

const APP_NAME: &str = "brumm";
/// The icon and `.desktop` file `scripts/install-desktop.sh` installs.
const APP_ICON: &str = "brumm";
const DESKTOP_ENTRY: &str = "brumm";
const DEFAULT_ACTION: &str = "default";
const OPEN_LABEL: &str = "Open";
const MESSAGE_CATEGORY: &str = "im.received";
const CALL_CATEGORY: &str = "call.incoming";
/// The server's default display time.
const SERVER_DEFAULT_TIMEOUT: i32 = -1;
/// Withdrawn calls and shown chats beyond this are forgotten (the server drops them too).
const MAX_TRACKED: usize = 256;

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn activation_token(&self, id: u32, activation_token: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

/// Server ids of what is on screen, both ways.
#[derive(Default)]
struct Shown {
    by_key: HashMap<AlertKey, u32>,
    targets: HashMap<u32, Option<ConversationId>>,
    /// The token the server sent just before the click (spec 1.2).
    tokens: HashMap<u32, String>,
}

impl Shown {
    fn insert(&mut self, key: AlertKey, id: u32, target: Option<ConversationId>) {
        if self.targets.len() >= MAX_TRACKED {
            *self = Self::default();
        }
        self.by_key.insert(key, id);
        self.targets.insert(id, target);
    }

    fn remove(&mut self, id: u32) {
        self.by_key.retain(|_, shown| *shown != id);
        self.targets.remove(&id);
        self.tokens.remove(&id);
    }
}

pub async fn run(mut changes: mpsc::UnboundedReceiver<AlertChange>, on_click: OnClick) {
    let proxy = match connect().await {
        Ok(proxy) => proxy,
        Err(err) => {
            tracing::info!(?err, "no notification server, notifications are off");
            while changes.recv().await.is_some() {}
            return;
        }
    };
    let (Ok(mut actions), Ok(mut tokens), Ok(mut closed)) = (
        proxy.receive_action_invoked().await,
        proxy.receive_activation_token().await,
        proxy.receive_notification_closed().await,
    ) else {
        tracing::warn!("cannot subscribe to notification signals");
        return;
    };
    let mut shown = Shown::default();
    loop {
        tokio::select! {
            change = changes.recv() => match change {
                Some(change) => apply(&proxy, &mut shown, change).await,
                None => return,
            },
            Some(signal) = actions.next() => {
                let Ok(args) = signal.args() else { continue };
                if args.action_key != DEFAULT_ACTION {
                    continue;
                }
                if let Some(target) = shown.targets.get(&args.id) {
                    on_click(Click {
                        conversation: *target,
                        activation_token: shown.tokens.remove(&args.id),
                    });
                }
            }
            Some(signal) = tokens.next() => {
                if let Ok(args) = signal.args() && shown.targets.contains_key(&args.id) {
                    shown.tokens.insert(args.id, args.activation_token);
                }
            }
            Some(signal) = closed.next() => {
                if let Ok(args) = signal.args() {
                    shown.remove(args.id);
                }
            }
        }
    }
}

async fn connect() -> zbus::Result<NotificationsProxy<'static>> {
    let connection = zbus::Connection::session().await?;
    NotificationsProxy::new(&connection).await
}

async fn apply(proxy: &NotificationsProxy<'_>, shown: &mut Shown, change: AlertChange) {
    let result = match change {
        AlertChange::Show(alert) => show(proxy, shown, alert).await,
        AlertChange::Withdraw(key) => match shown.by_key.get(&key).copied() {
            Some(id) => {
                shown.remove(id);
                proxy.close_notification(id).await
            }
            None => Ok(()),
        },
    };
    if let Err(err) = result {
        tracing::debug!(?err, "notification failed");
    }
}

async fn show(proxy: &NotificationsProxy<'_>, shown: &mut Shown, alert: Alert) -> zbus::Result<()> {
    let replaces = shown.by_key.get(&alert.key).copied().unwrap_or(0);
    let category = match alert.key {
        AlertKey::Chat(_) => MESSAGE_CATEGORY,
        AlertKey::Call => CALL_CATEGORY,
    };
    let hints = HashMap::from([
        ("desktop-entry", Value::from(DESKTOP_ENTRY)),
        ("category", Value::from(category)),
    ]);
    let id = proxy
        .notify(
            APP_NAME,
            replaces,
            APP_ICON,
            &alert.title,
            &escape_markup(&alert.body),
            &[DEFAULT_ACTION, OPEN_LABEL],
            hints,
            SERVER_DEFAULT_TIMEOUT,
        )
        .await?;
    if replaces != 0 && replaces != id {
        shown.remove(replaces);
    }
    shown.insert(alert.key, id, alert.conversation);
    Ok(())
}

/// Servers with the `body-markup` capability read the body as a small HTML subset; message text
/// must show as typed.
fn escape_markup(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_shown_as_typed() {
        assert_eq!(
            escape_markup("<b>a & b</b>"),
            "&lt;b&gt;a &amp; b&lt;/b&gt;"
        );
    }

    #[test]
    fn shown_forgets_closed_notifications() {
        let mut shown = Shown::default();
        let chat = ConversationId::Direct([1; 32]);
        shown.insert(AlertKey::Chat(chat), 7, Some(chat));
        shown.tokens.insert(7, "token".into());
        shown.remove(7);
        assert!(shown.by_key.is_empty() && shown.targets.is_empty() && shown.tokens.is_empty());
    }

    /// Shows a real notification and replaces it (`cargo test -p brumm-app -- --ignored notification`).
    #[tokio::test]
    #[ignore = "needs a session bus with a notification server"]
    async fn notification_shows_and_replaces() {
        let proxy = connect().await.expect("notification server");
        let mut shown = Shown::default();
        let chat = ConversationId::Direct([1; 32]);
        for body in ["first <b>message</b>", "second replaces it"] {
            let alert = Alert {
                key: AlertKey::Chat(chat),
                title: "brumm test".into(),
                body: body.into(),
                conversation: Some(chat),
            };
            show(&proxy, &mut shown, alert).await.unwrap();
        }
        assert_eq!(shown.by_key.len(), 1);
        let id = shown.by_key[&AlertKey::Chat(chat)];
        proxy.close_notification(id).await.unwrap();
    }
}
