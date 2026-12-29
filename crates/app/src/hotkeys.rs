//! The keys for what the app does itself, which the user can change.

use std::collections::BTreeMap;

use gpui_kit::{Action, App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, NoAction, component::kbd::Kbd};

use crate::{
    shared::Shared,
    tab,
    workspace::{Bigger, CloseTab, NextTab, NormalSize, PreviousTab, Smaller},
};

pub struct Command {
    /// In the saved settings.
    pub id: &'static str,
    pub label: &'static str,
    usual: &'static [&'static str],
    /// Only there. Everywhere else these keys are free.
    terminal: bool,
    action: fn() -> Box<dyn Action>,
}

const TERMINAL: Option<&str> = Some("Terminal");

pub const COMMANDS: [Command; 10] = [
    Command { id: "paste", label: "Paste", usual: &["ctrl-shift-v"], terminal: true, action: || Box::new(tab::Paste) },
    Command { id: "copy", label: "Copy", usual: &["ctrl-shift-c"], terminal: true, action: || Box::new(tab::Copy) },
    Command { id: "find", label: "Find", usual: &["ctrl-shift-f"], terminal: false, action: || Box::new(tab::Find) },
    // No keys of its own, as they would be missing for the server.
    Command { id: "clear-buffer", label: "Clear buffer", usual: &[], terminal: true, action: || Box::new(tab::ClearBuffer) },
    Command { id: "next-tab", label: "Next tab", usual: &["ctrl-tab"], terminal: false, action: || Box::new(NextTab) },
    Command { id: "previous-tab", label: "Previous tab", usual: &["ctrl-shift-tab"], terminal: false, action: || Box::new(PreviousTab) },
    Command { id: "close-tab", label: "Close tab", usual: &["ctrl-shift-w"], terminal: false, action: || Box::new(CloseTab) },
    Command { id: "bigger", label: "Larger text", usual: &["ctrl-=", "ctrl-+"], terminal: false, action: || Box::new(Bigger) },
    Command { id: "smaller", label: "Smaller text", usual: &["ctrl--"], terminal: false, action: || Box::new(Smaller) },
    Command { id: "normal-size", label: "Normal text size", usual: &["ctrl-0"], terminal: false, action: || Box::new(NormalSize) },
];

/// What the user changed, by the id of the command. Empty is no key at all.
pub type Changed = BTreeMap<String, String>;

fn parse(key: &str) -> Option<Keystroke> {
    // With a space it would be several keys, one after the other.
    if key.contains(char::is_whitespace) { None } else { Keystroke::parse_with_os(key, gpui_kit::OperatingSystem::Windows).ok() }
}

impl Command {
    /// The keys it has. What makes no sense in the saved settings counts as not changed.
    fn keys<'a>(&self, changed: &'a Changed) -> Vec<&'a str> {
        match changed.get(self.id).map(String::as_str) {
            Some("") => Vec::new(),
            Some(key) if parse(key).is_some() => vec![key],
            _ => self.usual.to_vec(),
        }
    }

    pub fn is_changed(&self, changed: &Changed) -> bool {
        changed.contains_key(self.id)
    }

    /// Such as "Ctrl+Shift+V".
    pub fn shown(&self, changed: &Changed) -> Option<String> {
        self.keys(changed).first().and_then(|key| parse(key)).map(|key| Kbd::format(&key))
    }

    /// Takes these keys, unless something speaks against it.
    pub fn change(&self, key: &Keystroke, changed: &mut Changed) -> Result<(), String> {
        if !fits(key) {
            return Err(format!("{} is needed for typing. Add Ctrl or Alt.", Kbd::format(key)));
        }
        if key.modifiers.platform || (key.modifiers.alt && !key.modifiers.control && matches!(key.key.as_str(), "f4" | "space" | "tab")) {
            return Err(format!("{} belongs to Windows.", Kbd::format(key)));
        }
        let same = |k: &str| parse(k).is_some_and(|k| k.key == key.key && k.modifiers == key.modifiers);
        if let Some(other) = COMMANDS.iter().find(|c| c.id != self.id && c.keys(changed).into_iter().any(same)) {
            return Err(format!("{} is used for \"{}\" already.", Kbd::format(key), other.label));
        }
        if self.usual.first().is_some_and(|k| same(k)) {
            changed.remove(self.id);
        } else {
            changed.insert(self.id.into(), key.unparse(gpui_kit::OperatingSystem::Windows));
        }
        Ok(())
    }

    /// Goes back to the usual keys.
    pub fn reset(&self, changed: &mut Changed) -> Result<(), String> {
        let taken = |c: &&Command| c.id != self.id && c.keys(changed).iter().any(|k| self.usual.contains(k));
        if let Some(other) = COMMANDS.iter().find(taken) {
            return Err(format!("The usual keys of \"{}\" are used for \"{}\" now.", self.label, other.label));
        }
        changed.remove(self.id);
        Ok(())
    }
}

/// Whether a terminal and text fields can do without these keys.
fn fits(key: &Keystroke) -> bool {
    let (m, name) = (key.modifiers, key.key.as_str());
    if m.control && m.alt {
        // AltGr, which types letters on many keyboards.
        return key.key_char.is_none();
    }
    let function = name.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok());
    let moves = matches!(name, "insert" | "delete" | "home" | "end" | "pageup" | "pagedown" | "up" | "down" | "left" | "right");
    m.control || m.alt || m.platform || function || (m.shift && moves)
}

/// The keys of the component library, which are to stay, and what the user's own were set from.
struct Bound {
    library: Vec<KeyBinding>,
    changed: Changed,
}

impl Global for Bound {}

/// Comes after the settings were read.
pub fn init(cx: &mut App) {
    let library = cx.key_bindings().borrow().bindings().cloned().collect();
    let changed = Shared::settings(cx).hotkeys.clone();
    cx.set_global(Bound { library, changed });
    bind(cx);
    cx.observe_global::<Shared>(|cx| {
        if cx.global::<Bound>().changed != Shared::settings(cx).hotkeys {
            cx.global_mut::<Bound>().changed = Shared::settings(cx).hotkeys.clone();
            cx.clear_key_bindings();
            cx.bind_keys(cx.global::<Bound>().library.clone());
            bind(cx);
        }
    })
    .detach();
}

fn bind(cx: &mut App) {
    cx.bind_keys([
        // The component library uses these keys itself; in a terminal they go to the server.
        KeyBinding::new("tab", NoAction, TERMINAL),
        KeyBinding::new("shift-tab", NoAction, TERMINAL),
        KeyBinding::new("shift-f10", NoAction, TERMINAL),
        KeyBinding::new("escape", tab::FindClose, Some("FindBar")),
    ]);
    let changed = &cx.global::<Bound>().changed;
    let load = |c: &Command, key: &str| {
        let place = c.terminal.then(|| KeyBindingContextPredicate::parse("Terminal").ok()).flatten().map(Into::into);
        KeyBinding::load(key, (c.action)(), place, false, None, cx).ok()
    };
    let keys: Vec<_> = COMMANDS.iter().flat_map(|c| c.keys(changed).into_iter().filter_map(|key| load(c, key))).collect();
    cx.bind_keys(keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> Keystroke {
        parse(text).unwrap()
    }

    fn command(id: &str) -> &'static Command {
        COMMANDS.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn keys_can_be_changed_and_put_back() {
        let mut changed = Changed::new();
        let (paste, copy) = (command("paste"), command("copy"));
        assert_eq!(paste.shown(&changed).unwrap(), "Ctrl+Shift+V");
        paste.change(&key("shift-insert"), &mut changed).unwrap();
        assert_eq!((paste.shown(&changed).unwrap(), paste.keys(&changed)), ("Shift+Insert".into(), vec!["shift-insert"]));
        // The keys that are free now can be used for something else, but not twice.
        copy.change(&key("ctrl-shift-v"), &mut changed).unwrap();
        assert!(paste.change(&key("ctrl-shift-v"), &mut changed).unwrap_err().contains("\"Copy\""));
        assert!(paste.reset(&mut changed).is_err());
        copy.change(&key("ctrl-shift-c"), &mut changed).unwrap();
        paste.reset(&mut changed).unwrap();
        assert_eq!(changed, Changed::new());
        // Its second one counts too.
        assert!(paste.change(&key("ctrl-+"), &mut changed).is_err());
        changed.insert("paste".into(), String::new());
        assert_eq!(paste.shown(&changed), None);
        // As if someone edited the file.
        changed.insert("paste".into(), "ctrl-x-y-z q".into());
        assert_eq!(paste.keys(&changed), ["ctrl-shift-v"]);
    }

    #[test]
    fn keys_for_typing_are_refused() {
        for bad in ["a", "shift-a", "enter", "tab", "escape", "backspace", "up", "alt-f4", "alt-space", "win-v"] {
            assert!(command("find").change(&key(bad), &mut Changed::new()).is_err(), "{bad}");
        }
        for good in ["f3", "shift-f12", "ctrl-v", "alt-left", "shift-pageup", "ctrl-alt-t", "ctrl--"] {
            let mut changed: Changed = [("smaller".to_owned(), String::new())].into();
            command("find").change(&key(good), &mut changed).expect(good);
            // It has to survive being saved.
            assert_eq!(key(command("find").keys(&changed)[0]).modifiers, key(good).modifiers);
        }
    }
}
