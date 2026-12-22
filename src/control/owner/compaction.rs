//! Compacting the brain's conversation into a summary of itself. The user asks
//! for it from the panel, by saying or typing "compact the conversation", or
//! through the control API; a brain may also compact by itself when a turn
//! fills its context. No command starts while it runs. The pill shows
//! "Compacting" and then a line of the summary.
use crate::models::{CompactTrigger, Compaction, CompactionEvent};

use super::*;

/// How much of the summary the pill shows.
const NOTICE_CHARS: usize = 110;
pub(super) const COMPACTING: &str = "The conversation is being compacted";

pub(super) struct Compacting {
    pub trigger: CompactTrigger,
    /// A requested compaction runs between commands on its own future. One
    /// the brain started runs inside the turn's stream.
    pub task: Option<BoxFuture<'static, Result<Compaction, ModelError>>>,
}

/// "compact", "/compact", "compact the conversation", "compact this chat"…
pub(super) fn compact_request(text: &str) -> bool {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric() && c != '/')
                .to_lowercase()
        })
        .filter(|w| !w.is_empty() && !matches!(w.as_str(), "please" | "the" | "this" | "our"))
        .collect();
    match words.as_slice() {
        [verb] => verb == "compact" || verb == "/compact",
        [verb, object] => {
            verb == "compact" && matches!(object.as_str(), "conversation" | "chat" | "context")
        }
        _ => false,
    }
}

/// The summary as one line of plain text, cut at a word.
pub(super) fn summary_notice(summary: &str) -> String {
    let mut text = summary.to_owned();
    // Claude reasons in <analysis> before it writes <summary>.
    if let (Some(start), Some(end)) = (text.find("<analysis>"), text.find("</analysis>"))
        && start < end
    {
        text.replace_range(start..end + "</analysis>".len(), "");
    }
    let plain = text
        .replace("<summary>", " ")
        .replace("</summary>", " ")
        .lines()
        .map(|line| {
            line.trim()
                .trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '*' | '#'))
                .trim()
        })
        // Headings such as "1. Primary Request and Intent:" carry no content.
        .filter(|line| !line.is_empty() && !line.ends_with(':'))
        .collect::<Vec<_>>()
        .join(" ");
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if plain.chars().count() <= NOTICE_CHARS {
        return plain;
    }
    let cut: String = plain.chars().take(NOTICE_CHARS).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{}…", cut.trim_end_matches(|c: char| c.is_ascii_punctuation()))
}

impl Owner {
    pub(super) fn compacting(&self) -> bool {
        self.compaction.is_some()
    }

    /// Starts a requested compaction. It answers once it has started; the pill
    /// shows how it ends.
    pub(super) async fn compact_conversation(&mut self) -> Result<(), ControlError> {
        if self.compaction.is_some() {
            return Err(ControlError::InvalidRequest(COMPACTING.into()));
        }
        if !matches!(self.status.state, Ready | Listening | Paused) {
            return Err(ControlError::Blocked(self.status.state));
        }
        if self.job.is_some()
            || self.pending.is_some()
            || self.turn.is_some()
            || self.dialogue.as_ref().is_some_and(|brain| !brain.dormant)
        {
            return Err(ControlError::InvalidRequest(
                "Wait for the current command to finish".into(),
            ));
        }
        // A retained stream holds the brain's session. The next command opens another.
        if self.dialogue.as_ref().is_some_and(|brain| brain.dormant) {
            self.dialogue = None;
        }
        let brain = self.models.brain.clone();
        let session_id = self.status.session_id.clone();
        self.compaction = Some(Compacting {
            trigger: CompactTrigger::Manual,
            task: Some(Box::pin(async move { brain.compact(&session_id).await })),
        });
        tracing::info!("Compacting the conversation");
        self.show_compacting().await;
        Ok(())
    }

    /// The brain compacts by itself in the middle of a turn.
    pub(super) async fn compaction_event(&mut self, event: CompactionEvent) {
        match event {
            CompactionEvent::Started(trigger) => {
                if self.compaction.is_some() {
                    return;
                }
                tracing::info!(?trigger, "The brain is compacting the conversation");
                self.compaction = Some(Compacting {
                    trigger,
                    task: None,
                });
                // Summarizing takes a while. The turn deadline waits for it.
                if let Some(brain) = self.dialogue.as_mut() {
                    brain.deadline = None;
                }
                self.show_compacting().await;
            }
            CompactionEvent::Finished(result) => {
                if !self.compaction.as_ref().is_some_and(|c| c.task.is_none()) {
                    return;
                }
                if let Some(brain) = self.dialogue.as_mut().filter(|brain| !brain.dormant) {
                    brain.deadline = Some(Instant::now() + self.brain_timeout);
                }
                match result {
                    Ok(compaction) => self.compaction_done(Ok(compaction)).await,
                    Err(reason) => {
                        // The SDK gives up at once when there is too little to
                        // summarize, and tries again later. Nothing changed.
                        tracing::info!(%reason, "The brain did not compact the conversation");
                        self.compaction = None;
                        self.refresh_local_panel();
                    }
                }
                // The turn goes on.
                self.cue(HudCueKind::Phase(HudPhase::Thinking));
            }
        }
    }

    pub(super) async fn compaction_done(&mut self, result: Result<Compaction, ModelError>) {
        let Some(compacting) = self.compaction.take() else {
            return;
        };
        let notice = match &result {
            Ok(compaction) => {
                tracing::info!(
                    trigger = ?compaction.trigger,
                    pre_tokens = compaction.pre_tokens.unwrap_or_default(),
                    post_tokens = compaction.post_tokens.unwrap_or_default(),
                    "Conversation compacted"
                );
                match summary_notice(&compaction.summary) {
                    text if text.is_empty() => "Conversation compacted".into(),
                    text => text,
                }
            }
            Err(error) => {
                tracing::warn!(trigger = ?compacting.trigger, %error, "Conversation not compacted");
                self.report_error(error);
                match error {
                    ModelError::Unavailable(reason) => reason.clone(),
                    error => error.to_string(),
                }
            }
        };
        if compacting.task.is_some() {
            // Back from the compacting pill to the session's own state.
            if let Err(error) = self.present().await {
                self.report_error(error);
            }
        }
        self.cue(HudCueKind::Notice(notice));
        self.refresh_local_panel();
    }

    /// A pause, stop or reset ends the wait. The brain may still finish its
    /// summary; a requested one is then simply not shown.
    pub(super) fn cancel_compaction(&mut self) {
        if let Some(compacting) = self.compaction.take() {
            tracing::info!(trigger = ?compacting.trigger, "Stopped waiting for the compaction");
        }
    }

    async fn show_compacting(&mut self) {
        if let Err(error) = self.present().await {
            self.report_error(error);
        }
        self.cue(HudCueKind::Phase(HudPhase::Compacting));
        self.refresh_local_panel();
    }

    /// Outside a turn its feedback channel is closed, so send straight to the HUD.
    fn cue(&self, kind: HudCueKind) {
        self.overlay.feedback(HudCue {
            generation_id: self.status.generation_id,
            seq: self.hud_seq.fetch_add(1, Ordering::Relaxed) + 1,
            at: Instant::now(),
            kind,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_requests_are_short_and_explicit() {
        for text in [
            "compact",
            "/compact",
            "Compact the conversation.",
            "please compact this chat",
            "compact context",
        ] {
            assert!(compact_request(text), "{text}");
        }
        for text in [
            "compact the window",
            "make the window compact",
            "compact the conversation and open mail",
            "",
        ] {
            assert!(!compact_request(text), "{text}");
        }
    }

    #[test]
    fn notice_is_one_plain_line_cut_at_a_word() {
        let summary = "<analysis>\nthinking\n</analysis>\n<summary>\n1. Primary Request and Intent:\n   - Remember the code word PELICAN-42 and click the middle of the screen.\n   - The user asked which code word they gave; it was PELICAN-42.\n2. Pending Tasks:\n   - None.\n</summary>";
        let notice = summary_notice(summary);
        assert!(notice.starts_with("Remember the code word PELICAN-42"), "{notice}");
        assert!(!notice.contains('<') && !notice.contains("Pending Tasks"), "{notice}");
        assert!(notice.chars().count() <= NOTICE_CHARS + 1, "{notice}");
        assert!(notice.ends_with('…'), "{notice}");
        assert_eq!(summary_notice("Short."), "Short.");
        assert_eq!(summary_notice(""), "");
    }
}
