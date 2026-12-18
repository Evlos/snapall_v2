//! A small single-line text editor for GPUI forms.
//!
//! The settings window only needs two short fields (the save directory and
//! the JPEG quality) and the colour picker needs a hex field. They are edited
//! directly from the key events GPUI delivers, so the whole application stays
//! inside GPUI instead of pulling a native edit control into the window.

use gpui::{App, FocusHandle, Keystroke};

/// The editable state of one single-line field.
pub struct TextField {
    /// The focus handle the field is tracked with.
    pub focus: FocusHandle,
    /// The text in the field.
    pub text: String,
    /// The byte offset of the insertion point.
    pub cursor: usize,
    /// Whether the whole text is selected, so that the next edit replaces it.
    pub selected: bool,
}

/// A predicate that says whether a typed character belongs in the field.
pub type CharFilter = fn(char) -> bool;

impl TextField {
    /// Creates an empty field with a fresh focus handle.
    pub fn new(cx: &App) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            cursor: 0,
            selected: false,
        }
    }

    /// Creates a field with its initial text and the cursor at the end.
    pub fn with_text(text: impl Into<String>, cx: &App) -> Self {
        let mut field = Self::new(cx);
        field.set_text(text.into());
        field
    }

    /// Replaces the text and puts the cursor at the end.
    pub fn set_text(&mut self, text: String) {
        self.text = text;
        self.cursor = self.text.len();
        self.selected = false;
    }

    /// Handles one key press while the field has the focus.
    ///
    /// `allow` filters the characters that may be entered, and `max_chars`
    /// bounds the length of the field.
    pub fn handle_key(
        &mut self,
        keystroke: &Keystroke,
        cx: &mut App,
        allow: CharFilter,
        max_chars: usize,
    ) {
        if keystroke.modifiers.control {
            match keystroke.key.as_str() {
                "a" => {
                    self.selected = true;
                    return;
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let filtered: String = text
                            .chars()
                            .filter(|ch| allow(*ch) && !ch.is_control())
                            .collect();
                        if !filtered.is_empty() {
                            self.replace_selection(&filtered, max_chars);
                        }
                    }
                    return;
                }
                _ => return,
            }
        }

        match keystroke.key.as_str() {
            "backspace" => self.backspace(),
            "delete" => self.delete(),
            "left" => {
                if self.selected {
                    self.selected = false;
                } else {
                    self.cursor = self.previous_boundary(self.cursor);
                }
            }
            "right" => {
                if self.selected {
                    self.selected = false;
                } else {
                    self.cursor = self.next_boundary(self.cursor);
                }
            }
            "home" => {
                self.selected = false;
                self.cursor = 0;
            }
            "end" => {
                self.selected = false;
                self.cursor = self.text.len();
            }
            "space" => {
                if allow(' ') {
                    self.replace_selection(" ", max_chars);
                }
            }
            _ => {
                if let Some(text) = keystroke.key_char.as_deref() {
                    let filtered: String = text
                        .chars()
                        .filter(|ch| allow(*ch) && !ch.is_control())
                        .collect();
                    if !filtered.is_empty() {
                        self.replace_selection(&filtered, max_chars);
                    }
                }
            }
        }
    }

    /// Replaces the selection (or inserts at the cursor) when the result fits.
    fn replace_selection(&mut self, replacement: &str, max_chars: usize) {
        let (prefix, suffix) = if self.selected {
            ("", "")
        } else {
            let cursor = self.cursor.min(self.text.len());
            self.text.split_at(cursor)
        };

        let count = prefix.chars().count() + suffix.chars().count() + replacement.chars().count();
        if count > max_chars {
            return;
        }

        let mut next = String::with_capacity(prefix.len() + replacement.len() + suffix.len());
        next.push_str(prefix);
        next.push_str(replacement);
        next.push_str(suffix);

        self.cursor = prefix.len() + replacement.len();
        self.text = next;
        self.selected = false;
    }

    fn backspace(&mut self) {
        if self.selected {
            self.text.clear();
            self.cursor = 0;
            self.selected = false;
            return;
        }
        if self.cursor > 0 {
            let previous = self.previous_boundary(self.cursor);
            self.text.replace_range(previous..self.cursor, "");
            self.cursor = previous;
        }
    }

    fn delete(&mut self) {
        if self.selected {
            self.text.clear();
            self.cursor = 0;
            self.selected = false;
            return;
        }
        if self.cursor < self.text.len() {
            let next = self.next_boundary(self.cursor);
            self.text.replace_range(self.cursor..next, "");
        }
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.text
            .char_indices()
            .rev()
            .find_map(|(index, _)| (index < offset).then_some(index))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.text
            .char_indices()
            .find_map(|(index, _)| (index > offset).then_some(index))
            .unwrap_or(self.text.len())
    }
}
