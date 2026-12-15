//! Keyboard-layout-aware navigation keys.
//!
//! The arrows and `j`/`k` (cursor), `J`/`K` (detail pane) always work. With
//! the bépo layout, `s`/`r` and `S`/`R` do the same (the user's nvim mapping
//! `j→s, k→r, J→S, K→R`). The layout is resolved once by [`Keymap::detect`]
//! when the TUI opens and handed to [`super::app::App::with_keymap`]; tests
//! use [`Keymap::Qwerty`] unless they say otherwise.

use std::io::Write;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::sys::exec::{Cmd, Runner};

/// Environment variable forcing the layout: `bepo` or `qwerty`.
pub const OVERRIDE_VAR: &str = "PROGENES_KEYMAP";

/// Active keyboard layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Keymap {
    /// `j`/`k` move, `J`/`K` scroll the detail pane.
    #[default]
    Qwerty,
    /// `s`/`r` move, `S`/`R` scroll the detail pane (`j`/`k`/`J`/`K` still work).
    Bepo,
}

/// A navigation key, whatever the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// Cursor up (`↑`, `k`, bépo `r`).
    Up,
    /// Cursor down (`↓`, `j`, bépo `s`).
    Down,
    /// Detail pane up (`K`, bépo `R`).
    DetailUp,
    /// Detail pane down (`J`, bépo `S`).
    DetailDown,
}

impl Keymap {
    /// Layout name shown in the help.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Qwerty => "qwerty",
            Self::Bepo => "bépo",
        }
    }

    /// Cursor keys for the help (`"j k"` / `"s r"`).
    #[must_use]
    pub fn move_keys(self) -> &'static str {
        match self {
            Self::Qwerty => "j k",
            Self::Bepo => "s r",
        }
    }

    /// Arrows and cursor keys for the help bar (`"↑↓ j k"` / `"↑↓ s r"`).
    #[must_use]
    pub fn move_hint(self) -> &'static str {
        match self {
            Self::Qwerty => "↑↓ j k",
            Self::Bepo => "↑↓ s r",
        }
    }

    /// The navigation meaning of `key`, if any. Letters only count without
    /// Ctrl/Alt; text-input modes must not call this.
    #[must_use]
    pub fn nav(self, key: &KeyEvent) -> Option<Nav> {
        match key.code {
            KeyCode::Up => return Some(Nav::Up),
            KeyCode::Down => return Some(Nav::Down),
            _ => {}
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        let KeyCode::Char(c) = key.code else {
            return None;
        };
        match (c, self) {
            ('k', _) | ('r', Self::Bepo) => Some(Nav::Up),
            ('j', _) | ('s', Self::Bepo) => Some(Nav::Down),
            ('K', _) | ('R', Self::Bepo) => Some(Nav::DetailUp),
            ('J', _) | ('S', Self::Bepo) => Some(Nav::DetailDown),
            _ => None,
        }
    }

    /// Resolves the layout once, at TUI startup:
    ///
    /// 1. `PROGENES_KEYMAP` = `bepo` | `qwerty` (case-insensitive); another
    ///    value is reported on `err` and ignored.
    /// 2. `os == "macos"`: `defaults read com.apple.HIToolbox
    ///    AppleCurrentKeyboardLayoutInputSourceID` contains `bépo`/`bepo`
    ///    (any case) or `PC` (as the user's nvim `is_in_bepo()`).
    /// 3. `os == "linux"`: the `variant` line of `setxkbmap -query`, else
    ///    `XKB_DEFAULT_VARIANT`, contains `bepo`.
    /// 4. Anything else, or a failed command: [`Keymap::Qwerty`].
    pub fn detect(
        runner: &dyn Runner,
        os: &str,
        env: &dyn Fn(&str) -> Option<String>,
        err: &mut dyn Write,
    ) -> Self {
        if let Some(value) = env(OVERRIDE_VAR).filter(|v| !v.is_empty()) {
            match value.to_lowercase().as_str() {
                "bepo" | "bépo" => return Self::Bepo,
                "qwerty" => return Self::Qwerty,
                _ => {
                    let _ = writeln!(
                        err,
                        "warning: ignoring {OVERRIDE_VAR}={value:?} (expected `bepo` or `qwerty`)"
                    );
                }
            }
        }
        match os {
            "macos" => {
                let cmd = Cmd::new("defaults").args([
                    "read",
                    "com.apple.HIToolbox",
                    "AppleCurrentKeyboardLayoutInputSourceID",
                ]);
                match runner.run(&cmd) {
                    Ok(out) if out.success() && macos_is_bepo(&out.stdout_str()) => Self::Bepo,
                    _ => Self::Qwerty,
                }
            }
            "linux" => {
                let cmd = Cmd::new("setxkbmap").arg("-query");
                let variant = match runner.run(&cmd) {
                    Ok(out) if out.success() => out
                        .stdout_str()
                        .lines()
                        .find_map(|line| line.trim().strip_prefix("variant:").map(str::to_owned)),
                    _ => None,
                }
                .or_else(|| env("XKB_DEFAULT_VARIANT"));
                if variant.is_some_and(|v| v.to_lowercase().contains("bepo")) {
                    Self::Bepo
                } else {
                    Self::Qwerty
                }
            }
            _ => Self::Qwerty,
        }
    }
}

fn macos_is_bepo(layout: &str) -> bool {
    let lower = layout.to_lowercase();
    lower.contains("bépo") || lower.contains("bepo") || layout.contains("PC")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::exec::{FakeRunner, Output};

    const DEFAULTS: [&str; 4] = [
        "defaults",
        "read",
        "com.apple.HIToolbox",
        "AppleCurrentKeyboardLayoutInputSourceID",
    ];

    fn detect(runner: &FakeRunner, os: &str, vars: &[(&str, &str)]) -> (Keymap, String) {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let env = move |name: &str| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        let mut err = Vec::new();
        let keymap = Keymap::detect(runner, os, &env, &mut err);
        (keymap, String::from_utf8_lossy(&err).into_owned())
    }

    fn mac(layout: &str) -> Keymap {
        let runner = FakeRunner::new();
        runner.on(DEFAULTS, Output::ok(format!("{layout}\n")));
        detect(&runner, "macos", &[]).0
    }

    #[test]
    fn override_wins_without_running_anything() {
        let runner = FakeRunner::new();
        for (value, expected) in [
            ("bepo", Keymap::Bepo),
            ("BEPO", Keymap::Bepo),
            ("Bépo", Keymap::Bepo),
            ("qwerty", Keymap::Qwerty),
            ("QWERTY", Keymap::Qwerty),
        ] {
            let (keymap, err) = detect(&runner, "macos", &[(OVERRIDE_VAR, value)]);
            assert_eq!(keymap, expected, "{value}");
            assert_eq!(err, "");
        }
        assert_eq!(runner.call_lines(), Vec::<String>::new());
    }

    #[test]
    fn unknown_override_warns_and_falls_back_to_detection() {
        let runner = FakeRunner::new();
        runner.on(DEFAULTS, Output::ok("com.apple.keylayout.French-PC\n"));
        let (keymap, err) = detect(&runner, "macos", &[(OVERRIDE_VAR, "azerty")]);
        assert_eq!(keymap, Keymap::Bepo);
        assert!(err.contains("PROGENES_KEYMAP=\"azerty\""), "{err}");
    }

    #[test]
    fn macos_layouts() {
        assert_eq!(mac("com.apple.keylayout.French-PC"), Keymap::Bepo);
        assert_eq!(mac("com.apple.keylayout.French-bepo"), Keymap::Bepo);
        assert_eq!(mac("com.apple.keylayout.Bépo"), Keymap::Bepo);
        assert_eq!(mac("com.apple.keylayout.US"), Keymap::Qwerty);
        assert_eq!(mac("com.apple.keylayout.French"), Keymap::Qwerty);
    }

    #[test]
    fn macos_failure_is_qwerty() {
        let runner = FakeRunner::new();
        runner.on(DEFAULTS, Output::failure(1, "does not exist"));
        assert_eq!(detect(&runner, "macos", &[]).0, Keymap::Qwerty);
        let runner = FakeRunner::new();
        runner.on_spawn_error(DEFAULTS, "not found");
        assert_eq!(detect(&runner, "macos", &[]).0, Keymap::Qwerty);
    }

    #[test]
    fn linux_setxkbmap_variant() {
        let query = ["setxkbmap", "-query"];
        let runner = FakeRunner::new();
        runner.on(
            query,
            Output::ok("rules:      evdev\nmodel:      pc105\nlayout:     fr\nvariant:    bepo\n"),
        );
        assert_eq!(detect(&runner, "linux", &[]).0, Keymap::Bepo);

        let runner = FakeRunner::new();
        runner.on(
            query,
            Output::ok(
                "rules:      evdev\nmodel:      pc105\nlayout:     fr\nvariant:    bepo_afnor\n",
            ),
        );
        assert_eq!(detect(&runner, "linux", &[]).0, Keymap::Bepo);

        // No variant line ("PC" in the model is not a bépo hint on Linux).
        let runner = FakeRunner::new();
        runner.on(
            query,
            Output::ok("rules:      evdev\nmodel:      PC105\nlayout:     us\n"),
        );
        assert_eq!(detect(&runner, "linux", &[]).0, Keymap::Qwerty);

        let runner = FakeRunner::new();
        runner.on(query, Output::ok("layout:     fr\nvariant:    azerty\n"));
        assert_eq!(
            detect(&runner, "linux", &[("XKB_DEFAULT_VARIANT", "bepo")]).0,
            Keymap::Qwerty,
            "the setxkbmap variant wins over the environment"
        );
    }

    #[test]
    fn linux_falls_back_to_xkb_env() {
        let query = ["setxkbmap", "-query"];
        let runner = FakeRunner::new();
        runner.on_spawn_error(query, "not found");
        assert_eq!(
            detect(&runner, "linux", &[("XKB_DEFAULT_VARIANT", "bepo")]).0,
            Keymap::Bepo
        );
        assert_eq!(detect(&runner, "linux", &[]).0, Keymap::Qwerty);
        let runner = FakeRunner::new();
        runner.on(query, Output::failure(1, "cannot open display"));
        assert_eq!(
            detect(&runner, "linux", &[("XKB_DEFAULT_VARIANT", "bepo")]).0,
            Keymap::Bepo
        );
    }

    #[test]
    fn other_platforms_are_qwerty() {
        let runner = FakeRunner::new();
        assert_eq!(detect(&runner, "windows", &[]).0, Keymap::Qwerty);
        assert_eq!(runner.call_lines(), Vec::<String>::new());
    }

    #[test]
    fn nav_keys_by_layout() {
        let k = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        for keymap in [Keymap::Qwerty, Keymap::Bepo] {
            assert_eq!(keymap.nav(&KeyEvent::from(KeyCode::Up)), Some(Nav::Up));
            assert_eq!(keymap.nav(&KeyEvent::from(KeyCode::Down)), Some(Nav::Down));
            assert_eq!(keymap.nav(&k('j')), Some(Nav::Down));
            assert_eq!(keymap.nav(&k('k')), Some(Nav::Up));
            assert_eq!(keymap.nav(&k('J')), Some(Nav::DetailDown));
            assert_eq!(keymap.nav(&k('K')), Some(Nav::DetailUp));
            assert_eq!(keymap.nav(&k('x')), None);
        }
        assert_eq!(Keymap::Bepo.nav(&k('s')), Some(Nav::Down));
        assert_eq!(Keymap::Bepo.nav(&k('r')), Some(Nav::Up));
        assert_eq!(Keymap::Bepo.nav(&k('S')), Some(Nav::DetailDown));
        assert_eq!(Keymap::Bepo.nav(&k('R')), Some(Nav::DetailUp));
        for c in ['s', 'r', 'S', 'R'] {
            assert_eq!(Keymap::Qwerty.nav(&k(c)), None);
        }
        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(Keymap::Bepo.nav(&ctrl_s), None);
    }
}
