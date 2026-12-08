use std::collections::HashSet;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub body: String,
}

pub struct Watch {
    pub snapshots: mpsc::Receiver<Notification>,
}

pub fn spawn(notify: impl Fn() + Send + 'static) -> Watch {
    let (tx, snapshots) = mpsc::channel();
    thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let result = run(&tx, notify);
        if let Err(error) = result {
            crate::log::line("notifications", &format!("listener failed: {error}"));
        }
        unsafe {
            CoUninitialize();
        }
    });
    Watch { snapshots }
}

fn run(
    tx: &mpsc::Sender<Notification>,
    notify: impl Fn() + Send + 'static,
) -> windows_core::Result<()> {
    let listener = UserNotificationListener::Current()?;
    let access = listener.RequestAccessAsync()?.join()?;
    if access != UserNotificationListenerAccessStatus::Allowed {
        crate::log::line("notifications", "notification access is not allowed");
        return Ok(());
    }

    let existing = listener
        .GetNotificationsAsync(NotificationKinds::Toast)?
        .join()?;
    let mut seen: HashSet<u32> = existing
        .into_iter()
        .filter_map(|item| item.Id().ok())
        .collect();
    let mut reported_error = false;

    loop {
        thread::sleep(Duration::from_millis(750));
        let items = match listener
            .GetNotificationsAsync(NotificationKinds::Toast)
            .and_then(|operation| operation.join())
        {
            Ok(items) => {
                if reported_error {
                    crate::log::line("notifications", "notification listener recovered");
                }
                reported_error = false;
                items
            }
            Err(error) => {
                if !reported_error {
                    crate::log::line(
                        "notifications",
                        &format!("notification polling failed: {error}"),
                    );
                }
                reported_error = true;
                continue;
            }
        };
        let mut current = HashSet::new();
        let mut added = Vec::new();
        for item in items {
            let Ok(id) = item.Id() else { continue };
            current.insert(id);
            if seen.insert(id) {
                if let Some(notification) = read(item, id) {
                    added.push(notification);
                }
            }
        }
        seen.retain(|id| current.contains(id));
        added.sort_by_key(|item| item.id);
        for item in added {
            if tx.send(item).is_ok() {
                notify();
            } else {
                return Ok(());
            }
        }
    }
}

fn read(item: UserNotification, id: u32) -> Option<Notification> {
    let visual = item.Notification().ok()?.Visual().ok()?;
    let generic = KnownNotificationBindings::ToastGeneric().ok()?;
    let binding = visual.GetBinding(&generic).ok().or_else(|| {
        let bindings = visual.Bindings().ok()?;
        bindings.into_iter().next()
    })?;
    let text = binding.GetTextElements().ok()?;
    let lines: Vec<String> = text
        .into_iter()
        .filter_map(|element| element.Text().ok())
        .map(|value| clean(&value.to_string()))
        .filter(|value| !value.is_empty())
        .collect();
    let (title, body) = match lines.as_slice() {
        [] => return None,
        [title] => (title.clone(), String::new()),
        [title, rest @ ..] => (title.clone(), rest.join(" · ")),
    };
    let app = item
        .AppInfo()
        .and_then(|info| info.DisplayInfo())
        .and_then(|info| info.DisplayName())
        .ok()
        .map(|name| clean(&name.to_string()))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Windows".to_string());
    Some(Notification {
        id,
        app,
        title,
        body,
    })
}

fn clean(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn notification_text_is_flattened_to_one_line() {
        assert_eq!(
            clean("  Build\tfinished\nsuccessfully  "),
            "Build finished successfully"
        );
    }
}
