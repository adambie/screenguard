//! What a screen time warning says, when a parent wrote their own message.

use common::models::Warning;

/// The parent's message for a warning with `remaining` minutes left. Several
/// times can be crossed at once; the smallest of them speaks for all.
pub fn custom_message(warnings: &[Warning], remaining: i32) -> Option<&str> {
    warnings
        .iter()
        .filter(|w| i64::from(w.minutes) >= i64::from(remaining))
        .min_by_key(|w| w.minutes)
        .filter(|w| w.enabled && !w.message.trim().is_empty())
        .map(|w| w.message.as_str())
}

/// The notification's text: a parent's message goes under the time left, in
/// place of the built-in one. Notification bodies are markup, so it is escaped.
pub fn compose_body(time_left: String, built_in: String, custom: Option<&str>) -> String {
    let Some(message) = custom else { return built_in };
    let escaped = message.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("{time_left}\n{escaped}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warning(minutes: u32, enabled: bool, message: &str) -> Warning {
        Warning { minutes, enabled, message: message.to_string() }
    }

    fn list() -> Vec<Warning> {
        vec![warning(15, false, ""), warning(5, true, "Wrap up"), warning(2, true, "Save"), warning(1, false, "")]
    }

    #[test]
    fn the_message_of_the_smallest_crossed_time_is_used() {
        let w = list();
        assert_eq!(custom_message(&w, 5), Some("Wrap up"));
        assert_eq!(custom_message(&w, 4), Some("Wrap up"));
        assert_eq!(custom_message(&w, 2), Some("Save"));
        assert_eq!(custom_message(&w, 1), None);
        assert_eq!(custom_message(&w, 15), None);
        assert_eq!(custom_message(&w, 20), None);
        assert_eq!(custom_message(&[], 1), None);
    }

    #[test]
    fn a_custom_message_follows_the_time_left_and_is_not_markup() {
        assert_eq!(compose_body("2 left.".into(), "std".into(), Some("a<b & c>")), "2 left.\na&lt;b &amp; c&gt;");
        assert_eq!(compose_body("2 left.".into(), "std".into(), None), "std");
    }
}
