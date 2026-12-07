//! The panel icon: a StatusNotifierItem with a `com.canonical.dbusmenu`
//! menu, the pair KDE Plasma, XFCE, Cinnamon, LXQt, Budgie and GNOME's
//! AppIndicator extension all read.
//!
//! Specs: <https://www.freedesktop.org/wiki/Specifications/StatusNotifierItem/>
//! and the dbusmenu interface from libdbusmenu.

use super::dbus::{Bus, METHOD_CALL, Message, SIGNAL, Value};
use crate::icon::{self, Style};
use std::io;

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const MENU_IFACE: &str = "com.canonical.dbusmenu";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";

pub const ID_STATUS: i32 = 1;
pub const ID_COUNTRY: i32 = 3;
pub const ID_FLAG: i32 = 4;
pub const ID_IDEOLOGY: i32 = 5;
pub const ID_DATE: i32 = 6;
pub const ID_START: i32 = 8;
pub const ID_QUIT: i32 = 9;
pub const ID_DIFFICULTY: i32 = 10;
pub const ID_SUB_IDEOLOGY: i32 = 11;

/// What the menu shows; the app fills this in before each change.
pub struct MenuState {
    pub status: String,
    pub show_country: bool,
    pub show_flag: bool,
    pub show_ideology: bool,
    pub show_date: bool,
    pub show_difficulty: bool,
    pub show_sub_ideology: bool,
    pub start_on_login: bool,
}

pub struct Tray {
    bus: Bus,
    /// The bus name the item was registered under.
    name: String,
    revision: u32,
    /// Icon pixels in the protocol's ARGB order, at two sizes.
    pixmaps: Value,
}

impl Tray {
    pub fn new() -> io::Result<Tray> {
        let mut bus = Bus::session()?;
        // Inside Flatpak the sandbox doesn't allow owning a name; the unique
        // connection name works for registering too.
        let wanted = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let request = Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
            vec![Value::str(&wanted), Value::U32(4)],
        );
        let owned = bus.call(request).ok().and_then(|r| r.body.first().cloned()) == Some(Value::U32(1));
        let name = if owned { wanted } else { bus.unique_name.clone() };
        // Hear about the watcher (re)starting, as it does when Plasma restarts.
        let rule = format!(
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',\
             member='NameOwnerChanged',arg0='{WATCHER}'"
        );
        bus.call(Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            vec![Value::str(rule)],
        ))?;
        let pixmaps = Value::Array("(iiay)".into(), [22, 32, 48].map(pixmap).to_vec());
        let mut t = Tray { bus, name, revision: 1, pixmaps };
        t.register();
        Ok(t)
    }

    pub fn fd(&self) -> std::os::fd::RawFd {
        self.bus.fd()
    }

    pub fn pending(&self) -> bool {
        self.bus.pending()
    }

    fn register(&mut self) {
        let call = Message::call(
            WATCHER,
            "/StatusNotifierWatcher",
            WATCHER,
            "RegisterStatusNotifierItem",
            vec![Value::str(&self.name)],
        );
        match self.bus.call(call) {
            Ok(_) => crate::log!("panel icon registered"),
            Err(e) => crate::log!("no panel to show the icon in yet ({e}); Discord is still updated"),
        }
    }

    /// Tells the panel the tooltip and menu changed.
    pub fn changed(&mut self) {
        self.revision += 1;
        let _ = self.bus.send(&Message::signal(ITEM_PATH, ITEM_IFACE, "NewToolTip", vec![]));
        let _ = self.bus.send(&Message::signal(
            MENU_PATH,
            MENU_IFACE,
            "LayoutUpdated",
            vec![Value::U32(self.revision), Value::I32(0)],
        ));
    }

    /// Handles what arrived on the bus. Returns the ids of menu items clicked.
    pub fn process(&mut self, state: &MenuState) -> io::Result<Vec<i32>> {
        let mut clicked = Vec::new();
        for m in self.bus.receive()? {
            match m.kind {
                METHOD_CALL => {
                    let reply = self.answer(&m, state, &mut clicked);
                    let _ = self.bus.send(&reply);
                }
                SIGNAL if m.is("org.freedesktop.DBus", "NameOwnerChanged") => {
                    let new_owner = m.body.get(2).and_then(Value::as_str).unwrap_or_default();
                    if m.body.first().and_then(Value::as_str) == Some(WATCHER) && !new_owner.is_empty() {
                        self.register();
                    }
                }
                _ => {}
            }
        }
        Ok(clicked)
    }

    fn answer(&self, m: &Message, state: &MenuState, clicked: &mut Vec<i32>) -> Message {
        let arg_str = |i: usize| m.body.get(i).and_then(Value::as_str).unwrap_or_default();
        let arg_i32 = |i: usize| m.body.get(i).and_then(Value::as_i32).unwrap_or(0);
        let path = m.path.as_deref().unwrap_or_default();
        let ok = |body| Message::reply_to(m, body);
        let iface = m.interface.as_deref().unwrap_or_default();
        let member = m.member.as_deref().unwrap_or_default();
        match (path, iface, member) {
            (_, "org.freedesktop.DBus.Peer", "Ping") => ok(vec![]),
            (_, "org.freedesktop.DBus.Introspectable", "Introspect") => ok(vec![Value::str(introspect(path))]),
            (ITEM_PATH, PROPS_IFACE, "GetAll") if arg_str(0) == ITEM_IFACE => ok(vec![self.item_props(state)]),
            (MENU_PATH, PROPS_IFACE, "GetAll") if arg_str(0) == MENU_IFACE => ok(vec![menu_props()]),
            (ITEM_PATH | MENU_PATH, PROPS_IFACE, "Get") => {
                let all = if path == ITEM_PATH { self.item_props(state) } else { menu_props() };
                match lookup(&all, arg_str(1)) {
                    Some(v) => ok(vec![v]),
                    None => Message::error_for(m, "org.freedesktop.DBus.Error.UnknownProperty", arg_str(1)),
                }
            }
            // With ItemIsMenu set, panels open the menu themselves; these are no-ops.
            (ITEM_PATH, ITEM_IFACE, "Activate" | "SecondaryActivate" | "ContextMenu" | "Scroll") => ok(vec![]),
            (MENU_PATH, MENU_IFACE, "GetLayout") => {
                let parent = arg_i32(0);
                let layout = if parent == 0 {
                    self.layout(state)
                } else {
                    let item = items(state).into_iter().find(|(id, _)| *id == parent);
                    node(parent, item.map(|(_, p)| p).unwrap_or_else(|| Value::dict(vec![])), vec![])
                };
                ok(vec![Value::U32(self.revision), layout])
            }
            (MENU_PATH, MENU_IFACE, "GetGroupProperties") => {
                let ids: Vec<i32> = m
                    .body
                    .first()
                    .and_then(Value::as_array)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(Value::as_i32)
                    .collect();
                let props = items(state)
                    .into_iter()
                    .filter(|(id, _)| ids.is_empty() || ids.contains(id))
                    .map(|(id, p)| Value::Struct(vec![Value::I32(id), p]))
                    .collect();
                ok(vec![Value::Array("(ia{sv})".into(), props)])
            }
            (MENU_PATH, MENU_IFACE, "GetProperty") => {
                let item = items(state).into_iter().find(|(id, _)| *id == arg_i32(0));
                match item.and_then(|(_, p)| lookup(&p, arg_str(1))) {
                    Some(v) => ok(vec![v]),
                    None => Message::error_for(m, "org.freedesktop.DBus.Error.InvalidArgs", "no such property"),
                }
            }
            (MENU_PATH, MENU_IFACE, "Event") => {
                if arg_str(1) == "clicked" {
                    clicked.push(arg_i32(0));
                }
                ok(vec![])
            }
            (MENU_PATH, MENU_IFACE, "EventGroup") => {
                for e in m.body.first().and_then(Value::as_array).unwrap_or_default() {
                    if let Value::Struct(f) = e
                        && f.get(1).and_then(Value::as_str) == Some("clicked")
                        && let Some(id) = f.first().and_then(Value::as_i32)
                    {
                        clicked.push(id);
                    }
                }
                ok(vec![Value::Array("i".into(), vec![])])
            }
            (MENU_PATH, MENU_IFACE, "AboutToShow") => ok(vec![Value::Bool(false)]),
            (MENU_PATH, MENU_IFACE, "AboutToShowGroup") => {
                ok(vec![Value::Array("i".into(), vec![]), Value::Array("i".into(), vec![])])
            }
            _ => Message::error_for(m, "org.freedesktop.DBus.Error.UnknownMethod", "no such method"),
        }
    }

    fn item_props(&self, state: &MenuState) -> Value {
        let no_pixmaps = || Value::Array("(iiay)".into(), vec![]);
        Value::dict(vec![
            ("Category", Value::str("ApplicationStatus")),
            ("Id", Value::str(env!("CARGO_PKG_NAME"))),
            ("Title", Value::str(crate::TITLE)),
            ("Status", Value::str("Active")),
            ("WindowId", Value::I32(0)),
            ("IconName", Value::str("")),
            ("IconPixmap", self.pixmaps.clone()),
            ("IconThemePath", Value::str("")),
            ("OverlayIconName", Value::str("")),
            ("OverlayIconPixmap", no_pixmaps()),
            ("AttentionIconName", Value::str("")),
            ("AttentionIconPixmap", no_pixmaps()),
            ("AttentionMovieName", Value::str("")),
            (
                "ToolTip",
                Value::Struct(vec![
                    Value::str(""),
                    no_pixmaps(),
                    Value::str(crate::TITLE),
                    Value::str(escape(&state.status)),
                ]),
            ),
            ("ItemIsMenu", Value::Bool(true)),
            ("Menu", Value::Path(MENU_PATH.into())),
        ])
    }

    fn layout(&self, state: &MenuState) -> Value {
        let children = items(state).into_iter().map(|(id, p)| Value::variant(node(id, p, vec![]))).collect();
        node(0, Value::dict(vec![("children-display", Value::str("submenu"))]), children)
    }
}

fn node(id: i32, props: Value, children: Vec<Value>) -> Value {
    Value::Struct(vec![Value::I32(id), props, Value::Array("v".into(), children)])
}

fn menu_props() -> Value {
    Value::dict(vec![
        ("Version", Value::U32(3)),
        ("TextDirection", Value::str("ltr")),
        ("Status", Value::str("normal")),
        ("IconThemePath", Value::Array("s".into(), vec![])),
    ])
}

/// The menu: status line, display options, then start on login and Quit.
fn items(s: &MenuState) -> Vec<(i32, Value)> {
    let check = |label: &str, on: bool, enabled: bool| {
        Value::dict(vec![
            ("label", Value::str(label)),
            ("enabled", Value::Bool(enabled)),
            ("toggle-type", Value::str("checkmark")),
            ("toggle-state", Value::I32(on as i32)),
        ])
    };
    let separator = || Value::dict(vec![("type", Value::str("separator"))]);
    vec![
        (ID_STATUS, Value::dict(vec![("label", Value::str(&s.status)), ("enabled", Value::Bool(false))])),
        (2, separator()),
        (ID_COUNTRY, check("Show country", s.show_country, true)),
        // The flag only shows next to the country name.
        (ID_FLAG, check("Show flag", s.show_flag, s.show_country)),
        (ID_IDEOLOGY, check("Show ideology", s.show_ideology, true)),
        (ID_SUB_IDEOLOGY, check("Leader's ideology", s.show_sub_ideology, s.show_ideology)),
        (ID_DATE, check("Show date", s.show_date, true)),
        (ID_DIFFICULTY, check("Show difficulty", s.show_difficulty, true)),
        (7, separator()),
        (ID_START, check("Start on login", s.start_on_login, true)),
        (ID_QUIT, Value::dict(vec![("label", Value::str("Quit")), ("icon-name", Value::str("application-exit"))])),
    ]
}

/// A value from an `a{sv}`, as the variant `Get` returns.
fn lookup(dict: &Value, key: &str) -> Option<Value> {
    dict.as_array()?.iter().find_map(|e| match e {
        Value::DictEntry(k, v) if k.as_str() == Some(key) => Some((**v).clone()),
        _ => None,
    })
}

/// One icon size as `(width, height, ARGB bytes)`.
fn pixmap(size: u32) -> Value {
    let mut px = icon::rgba(Style::Outlined, size);
    for p in px.as_chunks_mut::<4>().0 {
        p.rotate_right(1);
    }
    Value::Struct(vec![Value::I32(size as i32), Value::I32(size as i32), Value::Bytes(px)])
}

/// The tooltip text may carry a little HTML, so names with `&` or `<` need escaping.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn introspect(path: &str) -> String {
    let body = match path {
        ITEM_PATH => {
            r#"<interface name="org.kde.StatusNotifierItem">
  <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
  <signal name="NewToolTip"/><signal name="NewIcon"/>
  <property name="Category" type="s" access="read"/><property name="Id" type="s" access="read"/>
  <property name="Title" type="s" access="read"/><property name="Status" type="s" access="read"/>
  <property name="WindowId" type="i" access="read"/><property name="IconName" type="s" access="read"/>
  <property name="IconPixmap" type="a(iiay)" access="read"/>
  <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
  <property name="ItemIsMenu" type="b" access="read"/><property name="Menu" type="o" access="read"/>
</interface>"#
        }
        MENU_PATH => {
            r#"<interface name="com.canonical.dbusmenu">
  <method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
  <method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/></method>
  <method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
  <method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
  <method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
  <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
  <method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/></method>
  <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
  <property name="Version" type="u" access="read"/><property name="TextDirection" type="s" access="read"/>
  <property name="Status" type="s" access="read"/><property name="IconThemePath" type="as" access="read"/>
</interface>"#
        }
        "/" => r#"<node name="StatusNotifierItem"/><node name="MenuBar"/>"#,
        _ => "",
    };
    format!(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \
         \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n{body}\n</node>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_markup_is_escaped() {
        assert_eq!(escape("Playing <Sweden & Norway>"), "Playing &lt;Sweden &amp; Norway&gt;");
    }

    #[test]
    fn menu_layout_has_the_expected_shape() {
        let s = MenuState {
            status: "In the main menu".into(),
            show_country: false,
            show_flag: true,
            show_ideology: true,
            show_date: true,
            show_difficulty: true,
            show_sub_ideology: true,
            start_on_login: false,
        };
        let it = items(&s);
        assert_eq!(it.len(), 11);
        let flag = &it.iter().find(|(id, _)| *id == ID_FLAG).unwrap().1;
        assert_eq!(
            lookup(flag, "enabled"),
            Some(Value::variant(Value::Bool(false))),
            "flag greys out with country off"
        );
        assert_eq!(pixmap(22).signature(), "(iiay)");
    }
}
