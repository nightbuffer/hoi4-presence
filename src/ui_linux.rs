//! The panel icon and its menu on Linux.
//!
//! Uses StatusNotifierItem over D-Bus, which KDE Plasma, XFCE, Cinnamon, LXQt,
//! Budgie and most other panels show directly. GNOME shows it with the
//! AppIndicator extension, which Ubuntu and Fedora ship. Without a panel that
//! understands it the app still runs and updates Discord; only the icon is
//! missing.

use crate::icon;
use crate::{Shared, autostart};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

struct Tray {
    shared: Arc<Shared>,
    quit: Sender<()>,
}

impl Tray {
    fn update_config(&mut self, change: impl FnOnce(&mut crate::config::Config)) {
        let mut c = self.shared.cfg.lock().unwrap_or_else(|e| e.into_inner());
        change(&mut c);
        c.save();
    }
}

impl ksni::Tray for Tray {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        env!("CARGO_PKG_NAME").into()
    }

    fn title(&self) -> String {
        crate::TITLE.into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // RGBA to ARGB, which is what the protocol carries.
        let mut data = icon::rgba(icon::current());
        for px in data.as_chunks_mut::<4>().0 {
            px.rotate_right(1);
        }
        vec![ksni::Icon { width: icon::SIZE as i32, height: icon::SIZE as i32, data }]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: crate::TITLE.into(), description: escape(&self.shared.status()), ..Default::default() }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let c = self.shared.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let check = |label: &str, checked: bool, enabled: bool, f: fn(&mut Tray)| {
            CheckmarkItem { label: label.into(), checked, enabled, activate: Box::new(f), ..Default::default() }.into()
        };
        vec![
            StandardItem { label: self.shared.status(), enabled: false, ..Default::default() }.into(),
            MenuItem::Separator,
            check("Show country", c.show_country, true, |t| t.update_config(|c| c.show_country = !c.show_country)),
            // The flag only shows next to the country name.
            check("Show flag", c.show_flag, c.show_country, |t| t.update_config(|c| c.show_flag = !c.show_flag)),
            check("Show ideology", c.show_ideology, true, |t| t.update_config(|c| c.show_ideology = !c.show_ideology)),
            check("Show date", c.show_date, true, |t| t.update_config(|c| c.show_date = !c.show_date)),
            MenuItem::Separator,
            check("Start on login", autostart::is_enabled(), true, |_| autostart::set(!autostart::is_enabled())),
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Tray| {
                    let _ = t.quit.send(());
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        // Keep the service: the panel may come back (Plasma restarts, for one).
        crate::log!("panel went away: {reason:?}");
        true
    }
}

/// The tooltip text may carry a little HTML, so names with `&` or `<` need escaping.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Lets the watcher thread refresh the icon's menu and tooltip.
#[derive(Clone)]
pub struct Waker(Option<Handle<Tray>>);

impl Waker {
    pub fn status_changed(&self) {
        if let Some(h) = &self.0 {
            // An empty update makes ksni re-read the menu and tooltip.
            h.update(|_| {});
        }
    }
}

/// Runs until Quit is chosen. `start_worker` is handed a waker once the icon is up.
pub fn run(shared: Arc<Shared>, start_worker: impl FnOnce(Waker)) {
    let (quit, quit_requested) = channel();
    // Kept here so that losing the icon never reads as Quit.
    let _keep_open = quit.clone();
    let tray = Tray { shared, quit };
    // Inside Flatpak the sandbox does not allow owning a bus name.
    let sandboxed = std::path::Path::new("/.flatpak-info").exists();
    let handle = match tray.disable_dbus_name(sandboxed).spawn() {
        Ok(h) => Some(h),
        Err(e) => {
            crate::log!("no panel icon ({e}); Discord is still updated");
            None
        }
    };
    start_worker(Waker(handle.clone()));
    // Without an icon there is no Quit, so the app runs until the session ends.
    let _ = quit_requested.recv();
    if let Some(h) = handle {
        h.shutdown().wait();
    }
}

/// A Yes/No question through the desktop's own dialog tool. With neither
/// kdialog nor zenity installed the answer is No, which the menu can change.
pub fn ask(title: &str, text: &str) -> bool {
    let kde = || Command::new("kdialog").args(["--title", title, "--yesno", text]).stderr(Stdio::null()).status();
    let gtk = || {
        Command::new("zenity")
            .args(["--question", "--title", title, "--text", text, "--no-wrap"])
            .stderr(Stdio::null())
            .status()
    };
    let first = if prefers_kde() { kde().or_else(|_| gtk()) } else { gtk().or_else(|_| kde()) };
    first.is_ok_and(|s| s.success())
}

/// A plain message through the desktop's own dialog tool, or the terminal.
pub fn tell(title: &str, text: &str) {
    let kde = || Command::new("kdialog").args(["--title", title, "--msgbox", text]).stderr(Stdio::null()).status();
    let gtk = || {
        Command::new("zenity")
            .args(["--info", "--title", title, "--text", text, "--no-wrap"])
            .stderr(Stdio::null())
            .status()
    };
    let shown = if prefers_kde() { kde().or_else(|_| gtk()) } else { gtk().or_else(|_| kde()) };
    if shown.is_err() {
        eprintln!("{text}");
    }
}

fn prefers_kde() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d.eq_ignore_ascii_case("KDE")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_markup_is_escaped() {
        assert_eq!(escape("Playing <Sweden & Norway>"), "Playing &lt;Sweden &amp; Norway&gt;");
    }
}
