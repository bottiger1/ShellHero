//! The default terminal theme, applied to the whole program.

use std::rc::Rc;

use gpui_kit::{
    App, SharedString, Window,
    component::{Theme as Look, ThemeConfig, ThemeMode},
};
use sshtabs_core::{store::Theme, term::Rgb};

use crate::{platform, shared::Shared};

const BLACK: Rgb = Rgb(0, 0, 0);
const WHITE: Rgb = Rgb(255, 255, 255);

/// `t` of the way from one colour to another.
fn mix(from: Rgb, to: Rgb, t: f32) -> Rgb {
    let part = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Rgb(part(from.0, to.0), part(from.1, to.1), part(from.2, to.2))
}

/// How well one colour can be read on another, from 1 to 21, as defined by WCAG.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let light = |c: Rgb| {
        let part = |v: u8| {
            let v = f32::from(v) / 255.;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * part(c.0) + 0.7152 * part(c.1) + 0.0722 * part(c.2)
    };
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn is_dark(background: Rgb) -> bool {
    contrast(background, WHITE) > contrast(background, BLACK)
}

/// The theme's text colour. A theme whose text cannot be read must not hide the way to change it.
fn text(theme: &Theme) -> Rgb {
    let plain = if is_dark(theme.background) { WHITE } else { BLACK };
    if contrast(theme.foreground, theme.background) < 3. { plain } else { theme.foreground }
}

fn config(theme: &Theme) -> ThemeConfig {
    let (bg, fg) = (theme.background, text(theme));
    let shade = |t| mix(bg, fg, t);
    // The normal colour or the bright one, whichever is easier to read.
    let sign = |i: usize| {
        let (a, b) = (theme.colors[i], theme.colors[i + 8]);
        let best = if contrast(a, bg) >= contrast(b, bg) { a } else { b };
        if contrast(best, bg) < 2. { fg } else { best }
    };
    let quiet = [0.6, 0.7, 0.8, 0.9].map(shade).into_iter().find(|c| contrast(*c, bg) >= 4.5).unwrap_or(fg);

    let mut config = ThemeConfig::default();
    config.name = theme.name.clone().into();
    config.mode = if is_dark(bg) { ThemeMode::Dark } else { ThemeMode::Light };
    let c = &mut config.colors;
    let hex = |c: Rgb| Some(SharedString::from(c.to_string()));
    for (place, color) in [
        (&mut c.background, bg),
        (&mut c.foreground, fg),
        (&mut c.border, shade(0.2)),
        (&mut c.input, shade(0.3)),
        (&mut c.ring, shade(0.5)),
        (&mut c.caret, fg),
        (&mut c.selection, theme.selection),
        (&mut c.muted, shade(0.1)),
        (&mut c.muted_foreground, quiet),
        (&mut c.primary, fg),
        (&mut c.primary_foreground, bg),
        (&mut c.secondary, shade(0.1)),
        (&mut c.secondary_foreground, fg),
        (&mut c.accent, shade(0.15)),
        (&mut c.accent_foreground, fg),
        (&mut c.list_hover, shade(0.1)),
        (&mut c.list_active, shade(0.18)),
        (&mut c.list_active_border, shade(0.3)),
        (&mut c.popover, shade(0.04)),
        (&mut c.popover_foreground, fg),
        (&mut c.sidebar, shade(0.04)),
        (&mut c.sidebar_foreground, fg),
        (&mut c.tab_bar, shade(0.04)),
        (&mut c.tab, shade(0.04)),
        (&mut c.tab_foreground, quiet),
        (&mut c.tab_active, bg),
        (&mut c.tab_active_foreground, fg),
        (&mut c.danger, sign(1)),
        (&mut c.success, sign(2)),
        (&mut c.warning, sign(3)),
        (&mut c.link, sign(4)),
        (&mut c.info, sign(6)),
    ] {
        *place = hex(color);
    }
    config
}

fn default_theme(cx: &App) -> Theme {
    Shared::get(cx).store.theme_for(&Default::default())
}

fn apply(theme: &Theme, window: &mut Window, cx: &mut App) {
    let config = Rc::new(config(theme));
    Look::update(cx, |look| look.apply_config(&config));
    title_bar(theme, window);
}

fn title_bar(theme: &Theme, window: &Window) {
    let bar = mix(theme.background, text(theme), 0.04);
    platform::color_title_bar(window, bar, text(theme), is_dark(theme.background));
}

/// Applies the default theme now and each time it changes.
pub fn follow(window: &mut Window, cx: &mut App) {
    let mut shown = default_theme(cx);
    apply(&shown, window, cx);
    // GPUI colours the title bar like Windows when that changes.
    window.observe_window_appearance(|window, cx| title_bar(&default_theme(cx), window)).detach();
    let window = window.window_handle();
    cx.observe_global::<Shared>(move |cx| {
        let theme = default_theme(cx);
        if theme != shown {
            shown = theme.clone();
            // The window may be in use by whatever made the change.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| apply(&theme, window, cx));
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use sshtabs_core::store::built_in;

    use super::*;

    fn read(color: &Option<SharedString>) -> Rgb {
        Rgb::parse(color.as_ref().unwrap()).unwrap()
    }

    #[test]
    fn every_theme_can_be_read() {
        let mut themes = built_in();
        let same = Theme { name: "Same".into(), foreground: Rgb(9, 9, 9), background: Rgb(9, 9, 9), ..themes[0].clone() };
        themes.push(same);
        for theme in themes {
            let c = config(&theme).colors;
            let bg = read(&c.background);
            for (color, least) in [(&c.foreground, 3.), (&c.muted_foreground, 3.), (&c.danger, 2.), (&c.success, 2.)] {
                assert!(contrast(read(color), bg) >= least, "{}: {color:?}", theme.name);
            }
        }
    }

    #[test]
    fn light_and_dark() {
        let mode = |name: &str| config(built_in().iter().find(|t| t.name == name).unwrap()).mode;
        assert!(mode("PuTTY").is_dark() && mode("Nord").is_dark());
        assert!(!mode("Light").is_dark() && !mode("Solarized Light").is_dark());
    }
}
