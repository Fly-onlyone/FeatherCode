//! Feather: why an agent did not start, in a sentence, with everything else behind "Details".

use super::*;

/// An error of the protocol is a short message and the data of the agent as JSON, in which the
/// sentence for the user can be. `None` when the text is not such an error.
fn sentence_of(error: &str) -> Option<SharedString> {
    error.match_indices(": ").find_map(|(index, separator)| {
        let message = error.get(..index)?;
        let data = error.get(index + separator.len()..)?;
        let sentence = match &serde_json::from_str::<serde_json::Value>(data).ok()? {
            serde_json::Value::String(text) => text.trim().to_owned(),
            serde_json::Value::Object(fields) => ["details", "message", "error"]
                .iter()
                .find_map(|name| fields.get(*name)?.as_str())
                .unwrap_or(message)
                .trim()
                .to_owned(),
            _ => return None,
        };
        (!sentence.is_empty()).then(|| sentence.into())
    })
}

impl ConversationView {
    pub(super) fn render_load_error_text(
        &self,
        error: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let sentence = sentence_of(error);
        let has_details = sentence.is_some();
        let shows_details = has_details && self.shows_load_error_details;
        v_flex()
            .w_full()
            .gap_1()
            .text_color(cx.theme().colors().text_muted)
            .child(sentence.unwrap_or_else(|| error.to_owned().into()))
            .when(has_details, |this| {
                this.child(
                    h_flex().child(
                        Button::new("load-error-details", "Details")
                            .label_size(LabelSize::Small)
                            .color(Color::Muted)
                            .end_icon(
                                Icon::new(if shows_details {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.shows_load_error_details = !this.shows_load_error_details;
                                cx.notify();
                            })),
                    ),
                )
            })
            .when(shows_details, |this| {
                this.child(
                    div()
                        .debug_selector(|| "load-error-details-text".into())
                        .child(error.to_owned()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::sentence_of;

    #[test]
    fn the_sentence_of_the_agent_is_found_in_the_error() {
        for (error, sentence) in [
            (
                "Internal error: {\n  \"details\": \"The program was not found at C:\\\\tools\\\\agent.exe: install it.\"\n}",
                Some("The program was not found at C:\\tools\\agent.exe: install it."),
            ),
            (
                "Internal error: \"The model is not known\"",
                Some("The model is not known"),
            ),
            (
                "Invalid proxy: fix or unset HTTPS_PROXY: {\n  \"startupFailureReason\": \"proxy_invalid\"\n}",
                Some("Invalid proxy: fix or unset HTTPS_PROXY"),
            ),
            ("Server exited with status exit code: 1", None),
            ("The agent is not installed", None),
        ] {
            assert_eq!(sentence_of(error).as_deref(), sentence, "{error}");
        }
    }
}
