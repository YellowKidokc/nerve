//! Select-and-fix writing assistant.
//!
//! One hotkey: use the current selection, or select the whole field when
//! nothing is selected, send it to the configured AI provider, and show the
//! corrected text in the `writer` popup. The popup can accept (paste over the
//! original), redo with a note ("don't drop the location"), or remember that
//! note as a standing rule that rides along on every later request.

use crate::api::ai::{self, ChatMessage};
use crate::config::{AiProvider, AiWorkflow, Config, WriterConfig};
use anyhow::{anyhow, Result};
use serde::Serialize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tracing::{info, warn};

#[derive(Debug, Clone, Default, Serialize)]
pub struct State {
    /// Bumped on every new fix so a slow reply cannot overwrite a newer one.
    pub seq: u64,
    /// "idle" | "working" | "ready" | "error"
    pub status: String,
    pub original: String,
    pub result: String,
    pub error: String,
    pub provider: String,
    /// Notes given with "Redo" for this text, oldest first.
    pub notes: Vec<String>,
    /// Window the text came from; focus returns here before pasting.
    #[serde(skip)]
    pub source_hwnd: isize,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State::default()))
}

pub fn snapshot() -> State {
    state().lock().unwrap().clone()
}

/// Grab the text to fix. Returns false when there is nothing to work on.
///
/// An existing selection is used as-is; only an empty selection triggers
/// Ctrl+A, so pressing the hotkey on already-selected text never widens it.
pub fn capture(cfg: &Config) -> bool {
    let hwnd = foreground_hwnd();
    let mut captured = crate::selection::capture(cfg);
    if captured.is_none() && cfg.writer.select_all_when_empty && !crate::selection::foreground_is_terminal() {
        send_ctrl_a();
        std::thread::sleep(Duration::from_millis(60));
        captured = crate::selection::capture(cfg);
    }
    let Some(capture) = captured else {
        info!("writer: nothing to fix");
        return false;
    };

    let mut s = state().lock().unwrap();
    s.seq += 1;
    s.status = "working".into();
    s.original = capture.text;
    s.result.clear();
    s.error.clear();
    s.notes.clear();
    s.source_hwnd = hwnd;
    true
}

/// Add a redo note for the current text. Returns false if there is no text.
pub fn add_note(note: &str) -> bool {
    let mut s = state().lock().unwrap();
    if s.original.is_empty() {
        return false;
    }
    s.seq += 1;
    s.status = "working".into();
    s.error.clear();
    let note = note.trim();
    if !note.is_empty() {
        s.notes.push(note.to_string());
    }
    true
}

/// Run the AI request for the current state and store the outcome.
pub async fn run(cfg: &Config) {
    let (seq, original, previous, notes) = {
        let s = state().lock().unwrap();
        (s.seq, s.original.clone(), s.result.clone(), s.notes.clone())
    };

    // File paths and links never reach the model: each is swapped for a
    // ⟦KEEPn⟧ token and put back verbatim afterwards.
    let (masked, kept) = protect(&original);
    let masked_prev = mask_known(&previous, &kept);
    let workflow = workflow(&cfg.writer);
    let (history, input) = conversation(&masked, &masked_prev, &notes);

    // The chosen provider first, then every other usable one, so a missing
    // or rejected key falls through to a provider that works.
    let mut outcome: Result<(String, String)> = Err(anyhow!("No AI provider is set up."));
    let mut failures: Vec<String> = Vec::new();
    for provider in candidates(cfg) {
        let name = provider.name.clone();
        let reply = ai::chat(&provider, Some(&workflow), &history, &input)
            .await
            .and_then(|text| restore(&clean(&text), &kept));
        match reply {
            Ok(text) => {
                if !failures.is_empty() {
                    info!("writer: fell back to {} ({})", name, failures.join("; "));
                }
                outcome = Ok((name, text));
                break;
            }
            Err(e) => {
                warn!("writer: {} failed: {:#}", name, e);
                failures.push(format!("{:#}", e));
            }
        }
    }
    if outcome.is_err() && !failures.is_empty() {
        outcome = Err(anyhow!("{}", failures.join("\n")));
    }

    let mut s = state().lock().unwrap();
    if s.seq != seq {
        return; // superseded by a newer fix or redo
    }
    match outcome {
        Ok((provider, text)) => {
            s.status = "ready".into();
            s.provider = provider;
            s.result = text;
        }
        Err(e) => {
            warn!("writer: {:#}", e);
            s.status = "error".into();
            s.error = format!("{:#}", e);
        }
    }
}

/// Return focus to the source window and paste the result over the selection.
///
/// The selection made at capture time is still active in the source app, so
/// the paste replaces exactly the text that was fixed.
pub fn accept(text: &str) {
    let hwnd = {
        let mut s = state().lock().unwrap();
        s.status = "idle".into();
        s.source_hwnd
    };
    let previous = crate::clipboard::current_text();
    focus_window(hwnd);
    std::thread::sleep(Duration::from_millis(120));
    crate::clipboard::paste_text(text);
    // Let the host app read the clipboard before restoring what was there.
    std::thread::sleep(Duration::from_millis(250));
    if let Some(prev) = previous {
        crate::selection::copy_result(&prev);
    }
}

/// Hand focus back without pasting (Escape / Cancel).
pub fn cancel() {
    let hwnd = {
        let mut s = state().lock().unwrap();
        s.seq += 1; // drop any reply still in flight
        s.status = "idle".into();
        s.source_hwnd
    };
    focus_window(hwnd);
}

/// Providers to try, in order: the chosen one (even if it lacks a key, so its
/// setup message is reported), then every other enabled provider that can
/// actually be called (has a key, or is local and needs none).
fn candidates(cfg: &Config) -> Vec<AiProvider> {
    let want = &cfg.writer.provider;
    let chosen = cfg
        .ai
        .providers
        .iter()
        .position(|p| p.name.eq_ignore_ascii_case(want))
        .or_else(|| {
            cfg.ai
                .providers
                .iter()
                .position(|p| p.provider_type.eq_ignore_ascii_case(want))
        });
    let mut out = Vec::new();
    if let Some(i) = chosen {
        let mut p = cfg.ai.providers[i].clone();
        if !cfg.writer.model.is_empty() {
            p.model = cfg.writer.model.clone();
        }
        out.push(p);
    }
    for (i, p) in cfg.ai.providers.iter().enumerate() {
        if Some(i) == chosen || !p.enabled {
            continue;
        }
        let usable = !ai::needs_key(p) || !ai::with_resolved_key(p).api_key.is_empty();
        if usable {
            out.push(p.clone());
        }
    }
    out
}

/// Is this whitespace-separated word a file path or link that must survive
/// untouched? Returns the protected span (trailing sentence punctuation is
/// left outside it).
fn protected_span(word: &str) -> Option<&str> {
    let w = word.trim_end_matches(|c: char| ".,;:!?)]}\"'".contains(c));
    let w = w.trim_start_matches(|c: char| "([{\"'".contains(c));
    let b = w.as_bytes();
    let is_drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    if w.contains("://") || w.starts_with("\\\\") || w.starts_with("www.") || is_drive {
        Some(w)
    } else {
        None
    }
}

fn token(i: usize) -> String {
    format!("\u{27E6}KEEP{}\u{27E7}", i + 1)
}

/// Swap every path/link for a ⟦KEEPn⟧ token. Returns the masked text and the
/// originals in token order.
fn protect(text: &str) -> (String, Vec<String>) {
    let mut kept: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if let Some(span) = protected_span(word) {
            if !kept.iter().any(|k| k == span) {
                kept.push(span.to_string());
            }
        }
    }
    (mask_known(text, &kept), kept)
}

/// Replace already-known spans with their tokens (longest first, so a link
/// that contains another is masked whole).
fn mask_known(text: &str, kept: &[String]) -> String {
    let mut order: Vec<usize> = (0..kept.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(kept[i].len()));
    let mut out = text.to_string();
    for i in order {
        out = out.replace(&kept[i], &token(i));
    }
    out
}

/// Put the originals back. A reply that dropped a token is rejected, since
/// pasting it would silently delete a path or link.
fn restore(text: &str, kept: &[String]) -> Result<String> {
    let mut out = text.to_string();
    for (i, k) in kept.iter().enumerate() {
        let t = token(i);
        if !out.contains(&t) {
            return Err(anyhow!("the AI dropped a file path or link ({}), so its answer was not used", k));
        }
        out = out.replace(&t, k);
    }
    Ok(out)
}

/// Ctrl+Space: select the whole field, fix it and paste the result straight
/// back with no popup. This step only captures; returns false when there is
/// nothing to fix.
pub fn capture_all(cfg: &Config) -> bool {
    if crate::selection::foreground_is_terminal() {
        return false;
    }
    let hwnd = foreground_hwnd();
    // Let go of Space first: some editors treat Ctrl+A with Space still down
    // as Ctrl+Space (autocomplete) rather than select-all.
    std::thread::sleep(Duration::from_millis(80));
    send_ctrl_a();
    std::thread::sleep(Duration::from_millis(60));
    let Some(capture) = crate::selection::capture(cfg) else {
        info!("writer quick: field is empty");
        return false;
    };
    let mut s = state().lock().unwrap();
    s.seq += 1;
    s.status = "working".into();
    s.original = capture.text;
    s.result.clear();
    s.error.clear();
    s.notes.clear();
    s.source_hwnd = hwnd;
    true
}

/// After `run`, paste the result over the still-selected field. Returns
/// false when there is no result to paste (an error, or a newer request).
pub fn finish_quick() -> bool {
    let (status, result, hwnd) = {
        let s = state().lock().unwrap();
        (s.status.clone(), s.result.clone(), s.source_hwnd)
    };
    if status != "ready" {
        return false;
    }
    // Only paste if the user is still in the same window.
    if foreground_hwnd() != hwnd {
        warn!("writer quick: focus moved; result kept in the popup instead");
        return false;
    }
    accept(&result);
    true
}

fn workflow(w: &WriterConfig) -> AiWorkflow {
    AiWorkflow {
        name: "Writer".into(),
        description: String::new(),
        provider: w.provider.clone(),
        system_prompt: system_prompt(w),
        user_template: String::new(),
        max_tokens: 4096,
        temperature: w.temperature,
    }
}

/// Base prompt plus the remembered rules, which take precedence.
pub fn system_prompt(w: &WriterConfig) -> String {
    let rules: Vec<&str> = w
        .rules
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .collect();
    if rules.is_empty() {
        return w.system_prompt.clone();
    }
    let mut out = w.system_prompt.clone();
    out.push_str("\n\nThe author's standing rules. They override anything above:");
    for r in rules {
        out.push_str("\n- ");
        out.push_str(r);
    }
    out
}

/// First pass sends the text alone. A redo replays the previous answer and
/// asks for a fresh correction of the original with every note applied.
fn conversation(original: &str, previous: &str, notes: &[String]) -> (Vec<ChatMessage>, String) {
    if notes.is_empty() || previous.is_empty() {
        return (Vec::new(), original.to_string());
    }
    let history = vec![
        ChatMessage {
            role: "user".into(),
            content: original.to_string(),
        },
        ChatMessage {
            role: "assistant".into(),
            content: previous.to_string(),
        },
    ];
    let mut input = String::from(
        "Correct my original text again, applying this feedback on your last attempt:",
    );
    for n in notes {
        input.push_str("\n- ");
        input.push_str(n);
    }
    input.push_str("\n\nReply with the corrected text only.");
    (history, input)
}

/// Strip wrappers models add despite instructions: a code fence or quotes
/// around the whole reply.
fn clean(text: &str) -> String {
    let mut t = text.trim();
    if t.starts_with("```") && t.ends_with("```") && t.len() >= 6 {
        t = &t[3..t.len() - 3];
        // Drop a language tag on the fence line.
        if let Some(nl) = t.find('\n') {
            if !t[..nl].contains(' ') {
                t = &t[nl + 1..];
            }
        }
        t = t.trim();
    }
    if t.len() >= 2
        && t.starts_with('"')
        && t.ends_with('"')
        && t[1..t.len() - 1].find('"').is_none()
    {
        t = &t[1..t.len() - 1];
    }
    t.to_string()
}

// ── Win32 ───────────────────────────────────────────────────────────────────

fn foreground_hwnd() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { GetForegroundWindow().0 as isize }
}

fn focus_window(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = SetForegroundWindow(HWND(hwnd as *mut _));
    }
}

fn send_ctrl_a() {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        key(VK_CONTROL, false),
        key(VK_A, false),
        key(VK_A, true),
        key(VK_CONTROL, true),
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opt-in integration check; never captures or pastes into a real window.
    #[test]
    #[ignore = "requires the local qwen3:4b-instruct Ollama model"]
    fn local_model_corrects_spelling_and_preserves_paths() {
        let mut cfg = Config::default();
        cfg.writer.provider = "Local verification".into();
        cfg.ai.providers = vec![AiProvider {
            name: cfg.writer.provider.clone(),
            provider_type: "ollama".into(),
            api_key: String::new(),
            endpoint: "http://127.0.0.1:11434/v1/chat/completions".into(),
            model: "qwen3:4b-instruct".into(),
            enabled: true,
        }];
        {
            let mut s = state().lock().unwrap();
            *s = State {
                seq: 1,
                status: "working".into(),
                original: "This sentense has a speling mistake. Keep D:\\GitHub\\nerve.".into(),
                ..State::default()
            };
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(run(&cfg));
        let s = snapshot();
        assert_eq!(s.status, "ready", "{}", s.error);
        assert!(s.result.contains("sentence"), "{}", s.result);
        assert!(s.result.contains("spelling"), "{}", s.result);
        assert!(s.result.contains("D:\\GitHub\\nerve"), "{}", s.result);
    }

    #[test]
    fn rules_are_appended_to_the_prompt() {
        let w = WriterConfig {
            rules: vec!["Keep locations.".into(), "  ".into()],
            ..WriterConfig::default()
        };
        let p = system_prompt(&w);
        assert!(p.starts_with(&w.system_prompt));
        assert!(p.ends_with("- Keep locations."));
        assert_eq!(p.matches("\n- ").count(), 1);
    }

    #[test]
    fn no_rules_leaves_prompt_alone() {
        let w = WriterConfig {
            rules: vec![],
            ..WriterConfig::default()
        };
        assert_eq!(system_prompt(&w), w.system_prompt);
    }

    #[test]
    fn redo_replays_previous_attempt_with_notes() {
        let (h, input) = conversation("teh cat", "the cat", &["keep Tulsa".into()]);
        assert_eq!(h.len(), 2);
        assert_eq!(h[1].content, "the cat");
        assert!(input.contains("- keep Tulsa"));
        let (h, input) = conversation("teh cat", "", &[]);
        assert!(h.is_empty());
        assert_eq!(input, "teh cat");
    }

    #[test]
    fn paths_and_links_round_trip_untouched() {
        let src = "see file://192.168.2.50/h_hp/Atom%20HTML/knowledge_graph_viewer.html, \
                   and D:\\GitHub\\FIS too (https://x.com/a?b=1).";
        let (masked, kept) = protect(src);
        assert_eq!(kept.len(), 3);
        assert!(!masked.contains("192.168"));
        assert!(masked.contains("\u{27E6}KEEP1\u{27E7},"));
        let reply = masked.replace("see", "See");
        let back = restore(&reply, &kept).unwrap();
        assert_eq!(back, src.replacen("see", "See", 1));
    }

    #[test]
    fn dropped_path_is_rejected() {
        let (_, kept) = protect("open C:\\x\\y.txt now");
        assert!(restore("Open it now.", &kept).is_err());
    }

    #[test]
    fn clean_strips_fences_and_wrapping_quotes() {
        assert_eq!(clean("```text\nhello there\n```"), "hello there");
        assert_eq!(clean("\"hello\""), "hello");
        assert_eq!(clean("say \"hi\" now"), "say \"hi\" now");
        assert_eq!(clean("\"a\" and \"b\""), "\"a\" and \"b\"");
    }
}
