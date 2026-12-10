//! The values of a connection form (ADR 0038): one set per connection, keyed by field.
//!
//! A connection belongs to the project, not to an environment, so a form has no environment
//! tabs. The editor keeps one input per field; [`FormValues`] holds what the inputs held when
//! the form was loaded or last read, so every form reads and writes values the same way.

use std::collections::HashMap;
use std::hash::Hash;

use gpui::{Context, Entity, Window};
use gpui_component::input::InputState;

/// Values of a connection form, keyed by field.
#[derive(Debug, Clone)]
pub struct FormValues<K> {
    /// The values.
    pub defaults: HashMap<K, String>,
}

impl<K> Default for FormValues<K> {
    fn default() -> Self {
        Self {
            defaults: HashMap::new(),
        }
    }
}

impl<K: Copy + Eq + Hash> FormValues<K> {
    /// The value of `k` (empty when not set).
    pub fn default_of(&self, k: K) -> String {
        self.defaults.get(&k).cloned().unwrap_or_default()
    }

    /// Store `v` as the value of `k`.
    pub fn put(&mut self, k: K, v: String) {
        self.defaults.insert(k, v);
    }

    /// Read every input into the values.
    pub fn commit(&mut self, inputs: &HashMap<K, Entity<InputState>>, cx: &gpui::App) {
        for (k, i) in inputs {
            self.put(*k, i.read(cx).value().to_string());
        }
    }

    /// Put the values into the inputs; `hint` gives each input's placeholder.
    pub fn load<V: 'static>(
        &self,
        inputs: &HashMap<K, Entity<InputState>>,
        hint: &dyn Fn(K) -> String,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        for (k, i) in inputs {
            let (value, ph) = (self.default_of(*k), hint(*k));
            i.update(cx, |i, cx| {
                i.set_value(value, window, cx);
                i.set_placeholder(ph, window, cx);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    enum F {
        Host,
    }

    #[test]
    fn values_are_stored_by_field() {
        let mut v = FormValues::<F>::default();
        assert_eq!(v.default_of(F::Host), "");
        v.put(F::Host, "db".into());
        assert_eq!(v.default_of(F::Host), "db");
    }
}
