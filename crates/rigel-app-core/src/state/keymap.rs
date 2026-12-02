//! Key chords, per-OS defaults, user overrides and conflict detection.

use std::collections::{BTreeMap, HashMap};

use super::commands::{COMMANDS, CommandSpec, Context, Os, When, command};

/// A single key press with modifiers. `mod` resolves to Cmd (macOS) or Ctrl.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chord {
    /// Control key.
    pub ctrl: bool,
    /// Alt/Option key.
    pub alt: bool,
    /// Shift key.
    pub shift: bool,
    /// Cmd/Super/Windows key.
    pub meta: bool,
    /// Lowercase key name (`"p"`, `"enter"`, `"f3"`, `"="`).
    pub key: String,
}

impl Chord {
    /// Parse `"mod+shift+p"`. `mod` is Cmd on macOS and Ctrl elsewhere.
    pub fn parse(s: &str, os: Os) -> Result<Chord, String> {
        let mut c = Chord {
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
            key: String::new(),
        };
        // A trailing "++" means the plus key.
        let (head, plus_key) = match s.strip_suffix("++") {
            Some(h) => (h, true),
            None => (s, false),
        };
        let mut parts: Vec<&str> = head.split('+').filter(|p| !p.is_empty()).collect();
        if plus_key {
            parts.push("plus");
        }
        for p in parts {
            match p.trim().to_ascii_lowercase().as_str() {
                "mod" => {
                    if os == Os::Mac {
                        c.meta = true
                    } else {
                        c.ctrl = true
                    }
                }
                "ctrl" | "control" => c.ctrl = true,
                "alt" | "option" | "opt" => c.alt = true,
                "shift" => c.shift = true,
                "cmd" | "meta" | "super" | "win" => c.meta = true,
                key => {
                    if !c.key.is_empty() {
                        return Err(format!("more than one key in {s:?}"));
                    }
                    c.key = match key {
                        "esc" => "escape".to_owned(),
                        "return" => "enter".to_owned(),
                        "plus" => "+".to_owned(),
                        "space" => " ".to_owned(),
                        k => k.to_owned(),
                    };
                }
            }
        }
        if c.key.is_empty() {
            return Err(format!("no key in {s:?}"));
        }
        Ok(c)
    }

    /// Text for menus: `⇧⌘P` on macOS, `Ctrl+Shift+P` elsewhere.
    pub fn display(&self, os: Os) -> String {
        let key = if self.key.chars().count() == 1 {
            self.key.to_uppercase()
        } else {
            let mut k = self.key.clone();
            if let Some(f) = k.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            k
        };
        if os == Os::Mac {
            let mut s = String::new();
            if self.ctrl {
                s.push('⌃');
            }
            if self.alt {
                s.push('⌥');
            }
            if self.shift {
                s.push('⇧');
            }
            if self.meta {
                s.push('⌘');
            }
            s + &key
        } else {
            let mut parts = Vec::new();
            if self.ctrl {
                parts.push("Ctrl".to_owned());
            }
            if self.alt {
                parts.push("Alt".to_owned());
            }
            if self.shift {
                parts.push("Shift".to_owned());
            }
            if self.meta {
                parts.push("Meta".to_owned());
            }
            parts.push(key);
            parts.join("+")
        }
    }
}

/// Two commands that would fire on the same chord in an overlapping context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The shared chord.
    pub chord: Chord,
    /// First command id.
    pub a: &'static str,
    /// Second command id.
    pub b: &'static str,
}

/// Why a binding change was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeymapError {
    /// No command with this id.
    UnknownCommand(String),
    /// A key string failed to parse.
    BadChord(String),
    /// The chord is already used by other commands in overlapping contexts.
    Conflicts(Vec<Conflict>),
}

impl std::fmt::Display for KeymapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownCommand(id) => write!(f, "unknown command {id}"),
            Self::BadChord(e) => write!(f, "bad key binding: {e}"),
            Self::Conflicts(c) => write!(f, "{} key binding conflict(s)", c.len()),
        }
    }
}

impl std::error::Error for KeymapError {}

/// Effective keybindings: defaults for an OS plus user overrides.
#[derive(Debug, Clone)]
pub struct Keymap {
    os: Os,
    /// id -> key strings. An empty list unbinds the command.
    overrides: BTreeMap<String, Vec<String>>,
    by_chord: HashMap<Chord, Vec<&'static CommandSpec>>,
}

impl Keymap {
    /// Defaults for `os`.
    pub fn new(os: Os) -> Self {
        Self::with_overrides(os, BTreeMap::new())
    }

    /// Defaults plus saved overrides. Overrides that no longer parse or name
    /// removed commands are ignored.
    pub fn with_overrides(os: Os, overrides: BTreeMap<String, Vec<String>>) -> Self {
        let mut k = Self {
            os,
            overrides,
            by_chord: HashMap::new(),
        };
        k.rebuild();
        k
    }

    /// The overrides, for saving to settings.
    pub fn overrides(&self) -> &BTreeMap<String, Vec<String>> {
        &self.overrides
    }

    fn keys_for(&self, spec: &CommandSpec) -> Vec<Chord> {
        let strs: Vec<&str> = match self.overrides.get(spec.id) {
            Some(o) => o.iter().map(String::as_str).collect(),
            None => spec.default_keys(self.os).to_vec(),
        };
        strs.into_iter()
            .filter_map(|s| Chord::parse(s, self.os).ok())
            .collect()
    }

    fn rebuild(&mut self) {
        let mut map: HashMap<Chord, Vec<&'static CommandSpec>> = HashMap::new();
        for spec in COMMANDS {
            for ch in self.keys_for(spec) {
                map.entry(ch).or_default().push(spec);
            }
        }
        self.by_chord = map;
    }

    /// Effective chords of a command.
    pub fn bindings(&self, id: &str) -> Vec<Chord> {
        command(id).map(|s| self.keys_for(s)).unwrap_or_default()
    }

    /// First chord of a command as menu text.
    pub fn display(&self, id: &str) -> Option<String> {
        self.bindings(id).first().map(|c| c.display(self.os))
    }

    /// Commands that already use `chord` in a context overlapping `id`'s.
    pub fn conflicts_for(&self, id: &str, chord: &Chord) -> Vec<Conflict> {
        let Some(me) = command(id) else {
            return vec![];
        };
        self.by_chord
            .get(chord)
            .into_iter()
            .flatten()
            .filter(|o| o.id != id && o.when.overlaps(me.when))
            .map(|o| Conflict {
                chord: chord.clone(),
                a: me.id,
                b: o.id,
            })
            .collect()
    }

    /// Every conflict in the current keymap.
    pub fn all_conflicts(&self) -> Vec<Conflict> {
        let mut out = Vec::new();
        for (chord, specs) in &self.by_chord {
            for (i, a) in specs.iter().enumerate() {
                for b in &specs[i + 1..] {
                    if a.when.overlaps(b.when) {
                        out.push(Conflict {
                            chord: chord.clone(),
                            a: a.id,
                            b: b.id,
                        });
                    }
                }
            }
        }
        out.sort_by(|x, y| (x.a, x.b).cmp(&(y.a, y.b)));
        out
    }

    /// Rebind `id` to `keys`. Refuses with [`KeymapError::Conflicts`] unless
    /// `force`, in which case the clashing chord is removed from the other commands.
    pub fn set_binding(&mut self, id: &str, keys: &[&str], force: bool) -> Result<(), KeymapError> {
        if command(id).is_none() {
            return Err(KeymapError::UnknownCommand(id.to_owned()));
        }
        let mut chords = Vec::new();
        for k in keys {
            chords.push(Chord::parse(k, self.os).map_err(KeymapError::BadChord)?);
        }
        let mut conflicts = Vec::new();
        for ch in &chords {
            conflicts.extend(self.conflicts_for(id, ch));
        }
        if !conflicts.is_empty() && !force {
            return Err(KeymapError::Conflicts(conflicts));
        }
        for cf in &conflicts {
            let Some(other) = command(cf.b) else { continue };
            let kept: Vec<String> = self
                .keys_for(other)
                .into_iter()
                .filter(|c| *c != cf.chord)
                .map(|c| chord_to_string(&c, self.os))
                .collect();
            self.overrides.insert(other.id.to_owned(), kept);
        }
        self.overrides.insert(
            id.to_owned(),
            keys.iter().map(|s| (*s).to_owned()).collect(),
        );
        self.rebuild();
        Ok(())
    }

    /// Remove all bindings of a command.
    pub fn unbind(&mut self, id: &str) {
        if command(id).is_some() {
            self.overrides.insert(id.to_owned(), vec![]);
            self.rebuild();
        }
    }

    /// Restore a command's default bindings.
    pub fn reset(&mut self, id: &str) {
        self.overrides.remove(id);
        self.rebuild();
    }

    /// The command to run for `chord` in `ctx`. If several match, the most
    /// specific `when` wins.
    pub fn lookup(&self, chord: &Chord, ctx: Context) -> Option<&'static CommandSpec> {
        self.by_chord
            .get(chord)?
            .iter()
            .filter(|s| s.when.matches(ctx))
            .min_by_key(|s| s.when.specificity_rank())
            .copied()
    }

    /// True if `when` has any context in which it is usable (sanity helper).
    pub fn is_reachable(when: When) -> bool {
        Context::all().any(|c| when.matches(c))
    }
}

fn chord_to_string(c: &Chord, _os: Os) -> String {
    let mut parts = Vec::new();
    if c.ctrl {
        parts.push("ctrl");
    }
    if c.alt {
        parts.push("alt");
    }
    if c.shift {
        parts.push("shift");
    }
    if c.meta {
        parts.push("meta");
    }
    let key = match c.key.as_str() {
        "+" => "plus",
        " " => "space",
        k => k,
    };
    parts.push(key);
    parts.join("+")
}
