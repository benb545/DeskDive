//! The character page the native host loads, and the messages it is sent.
//!
//! The page is assembled from `assets/jupie`: `page.html` with the
//! prototype's character code (`character.js`, extracted unchanged) and the
//! bridge (`bridge.js`) inlined. Every script and style carries a nonce that
//! is new for each load, and the Content-Security-Policy allows nothing
//! else: no network, no other scripts, no frames.

use serde::Serialize;
use serde_json::{Value, json};

const TEMPLATE: &str = include_str!("../../../assets/jupie/page.html");
const CHARACTER: &str = include_str!("../../../assets/jupie/character.js");
const BRIDGE: &str = include_str!("../../../assets/jupie/bridge.js");

/// Frame rates the page draws at when nothing moves, frames per second.
/// Anything moving draws at the display's rate.
pub const IDLE_FPS: u32 = 30;
pub const REST_FPS: u32 = 20;

/// A nonce for one page load: 128 random bits as hex.
pub fn nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The page with its first message, ready to load.
pub fn html(nonce: &str, first: &Value) -> String {
    let init = json!({
        "fps": { "idle": IDLE_FPS, "rest": REST_FPS },
        "message": first,
    });
    // JSON is valid JavaScript; "</" cannot close the script element early.
    let init = init.to_string().replace("</", "<\\/");
    TEMPLATE
        .replace("{{NONCE}}", nonce)
        .replace("{{INIT}}", &init)
        .replacen("/*{{CHARACTER}}*/", CHARACTER, 1)
        .replacen("/*{{BRIDGE}}*/", BRIDGE, 1)
}

/// What the page shows: the bridge's `mood` message.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Mood {
    pub s: &'static str,
    pub auto: bool,
    pub blinks: bool,
    pub follow: bool,
    pub hold: Option<&'static str>,
    pub dim: f64,
    pub level: &'static str,
    pub rest: bool,
}

/// Everything the page needs to show the current moment, sent after each
/// load and whenever it changes. Reduce motion is not sent: the page reads
/// the system setting itself and follows its changes.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Snapshot {
    pub mood: Mood,
    /// Where the eyes look while the menu is open.
    pub lock: Option<[f64; 2]>,
    pub run: bool,
}

/// A value for the page, to three decimals.
pub fn round(v: f32) -> f64 {
    (f64::from(v) * 1000.).round() / 1000.
}

impl Snapshot {
    /// Only what differs from `old`, as one message.
    pub fn changes(&self, old: Option<&Snapshot>) -> Option<Value> {
        let mut out = serde_json::Map::new();
        if old.is_none_or(|o| o.mood != self.mood) {
            out.insert("mood".into(), json!(self.mood));
        }
        if old.is_none_or(|o| o.lock != self.lock) {
            out.insert("lock".into(), json!(self.lock));
        }
        if old.is_none_or(|o| o.run != self.run) {
            out.insert("run".into(), json!(self.run));
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }

    pub fn full(&self) -> Value {
        json!(self)
    }
}

/// The script that delivers one message to the bridge.
pub fn script(message: &Value) -> String {
    format!("window.jupieBridge&&jupieBridge.send({message})")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mood() -> Mood {
        Mood {
            s: "idle",
            auto: true,
            blinks: false,
            follow: true,
            hold: None,
            dim: 1.,
            level: "none",
            rest: false,
        }
    }

    /// The page exactly as the overlay loads it while waiting for the wake
    /// word, for `assets/jupie/check/render.mjs --page`. Run with
    /// `DESKDIVE_JUPIE_PAGE=<file> cargo test --lib jupie::page::tests::dump -- --ignored`.
    #[test]
    #[ignore = "writes the page for the headless checks"]
    fn dump() {
        let path = std::env::var("DESKDIVE_JUPIE_PAGE").expect("DESKDIVE_JUPIE_PAGE=<file>");
        let mut character = crate::overlay::jupie::Character::default();
        let view = crate::overlay::jupie::View {
            visible: true,
            ..Default::default()
        };
        let step = character.update(tokio::time::Instant::now(), &view, &mut Default::default());
        std::fs::write(&path, html(&nonce(), &step.snapshot)).unwrap();
    }

    #[test]
    fn page_inlines_the_unchanged_character_under_a_strict_policy() {
        let n = nonce();
        assert_eq!(n.len(), 32);
        assert_ne!(n, nonce());
        let page = html(&n, &json!({ "mood": mood() }));
        assert!(page.starts_with("<!DOCTYPE html>"));
        assert!(
            page.contains(CHARACTER),
            "character.js must be inlined byte for byte"
        );
        assert!(page.contains(BRIDGE));
        assert!(!page.contains("{{"));
        // Character before bridge: the bridge drives the class.
        assert!(
            page.find("class Jupie").unwrap() < page.find("jupieBridge = Object.freeze").unwrap()
        );
        let csp = page
            .lines()
            .find(|l| l.contains("Content-Security-Policy"))
            .unwrap();
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains(&format!("script-src 'nonce-{n}'")));
        assert!(csp.contains("connect-src 'none'"));
        assert!(!csp.contains("unsafe"));
        // Every script and style element carries the nonce.
        let tags = page.matches("<script").count() + page.matches("<style").count();
        assert_eq!(page.matches(&format!("nonce=\"{n}\"")).count(), tags);
        // No network: no URLs outside the policy and comments.
        assert!(!page.contains("fonts.googleapis"));
        assert!(!page.contains("src=\"http"));
    }

    #[test]
    fn init_cannot_close_its_script_element() {
        let page = html("n", &json!({ "cue": "</script><script>alert(1)" }));
        assert!(!page.contains("</script><script>alert"));
    }

    #[test]
    fn snapshot_sends_only_changes() {
        let a = Snapshot {
            mood: mood(),
            lock: None,
            run: true,
        };
        let all = a.changes(None).unwrap();
        assert_eq!(all, a.full());
        assert_eq!(a.changes(Some(&a)), None);
        let b = Snapshot {
            lock: Some([0.5, 1.]),
            ..a.clone()
        };
        assert_eq!(b.changes(Some(&a)).unwrap(), json!({ "lock": [0.5, 1.0] }));
        let c = Snapshot {
            mood: Mood {
                s: "thinking",
                ..mood()
            },
            ..a.clone()
        };
        assert_eq!(c.changes(Some(&a)).unwrap()["mood"]["s"], "thinking");
        assert_eq!(
            script(&json!({ "level": 0.5 })),
            "window.jupieBridge&&jupieBridge.send({\"level\":0.5})"
        );
    }
}
