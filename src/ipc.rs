//! Crud-Code's IPC between tabs: what one tab's work tells another, and its user.
//!
//! A tab is a window's own (`ui::Pane`) or a host's (crate::host): the same code works on both
//! through `Tab`. What it says goes through `Session::tell` as an `Event`: a window's tab shows it
//! at once; a host's puts it in its log, and each window showing the tab shows it as its own (a
//! question waits there for whichever answers first; a tab opened for it opens alongside it).
//! Handoffs (ask_scratch, ask_work, /send) run where the asking tab's engine runs, so a tab on
//! another computer hands over there, as one here does here.

use crate::session::{Kind, Session};
use crate::ui::HandoffAsk;

/// What Crud-Code tells a tab's user (`Session::tell`).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum Event {
    /// A line in the conversation.
    Note(Kind, String),
    /// A desktop notification (its title and line) if the tab isn't in view; the tab lights up.
    Notice(String, String),
    /// A question for the user waiting in the tab (None: it's gone).
    Ask(Option<HandoffAsk>),
    /// Tab `0` (where the engine runs) was opened for this one's task: opened alongside it.
    Opened(u64),
    /// Tab `0`, doing this one's task, waits for the user (a permission, a question): shown in
    /// its place if this one is in front (it's waiting on it).
    Waiting(u64),
}

/// What a window does about a tab's events besides showing them.
#[derive(Debug, PartialEq, Eq)]
pub enum Follow {
    /// Open its host's tab `0` here too (`1`: in front; else behind).
    Open(u64, bool),
    /// Bring this window's tab `0` to the front.
    Show(u64),
}

/// Window tab `p`'s events, taken (`in_front`: it's the one shown, the window focused, nothing
/// over it): its host's question put in front once nothing else is asked there, and what else
/// the window does.
pub fn take(p: &mut crate::ui::Pane, in_front: bool) -> Vec<Follow> {
    let hosted = p.s.hosted.is_some();
    // (Not while the user's typing there: what they type stays where it is.)
    let looking = in_front && p.ed.is_empty();
    let mut out = Vec::new();
    for e in std::mem::take(&mut p.s.events) {
        match e {
            // Its host's question now (None: it's gone), in place of the one it had.
            Event::Ask(a) if hosted => {
                if p.host_ask {
                    (p.handoff, p.host_ask) = (None, false);
                }
                p.host_q = a;
            }
            Event::Opened(t) if hosted => out.push(Follow::Open(t, false)),
            // The tab doing its task waits for the user, who's looking at this one waiting on it.
            Event::Waiting(t) if looking => out.push(if hosted { Follow::Open(t, true) } else { Follow::Show(t) }),
            _ => {}
        }
    }
    if p.handoff.is_none()
        && let Some(q) = p.host_q.clone()
    {
        (p.handoff, p.host_ask) = (Some(q), true);
    }
    out
}

/// Tab `p`'s host's question was answered here: gone (the next one, if any, comes from there).
pub fn answered(p: &mut crate::ui::Pane) {
    (p.handoff, p.host_ask, p.host_q) = (None, false, None);
}

/// A tab, a window's or a host's.
pub trait Tab {
    /// Its id where its engine runs.
    fn id(&self) -> u64;
    fn s(&self) -> &Session;
    fn s_mut(&mut self) -> &mut Session;
    /// The question waiting in it.
    fn ask(&self) -> Option<&HandoffAsk>;
    fn set_ask(&mut self, a: Option<HandoffAsk>);
    /// Context for the user's next message (`/send`'s answer: a window's tabs only).
    fn queue_context(&mut self, text: &str);
    /// Its place in a row of tabs the user sees ("tab 2"): a window's.
    const NUMBERED: bool;
}

impl Tab for crate::ui::Pane {
    fn id(&self) -> u64 {
        self.id
    }
    fn s(&self) -> &Session {
        &self.s
    }
    fn s_mut(&mut self) -> &mut Session {
        &mut self.s
    }
    fn ask(&self) -> Option<&HandoffAsk> {
        self.handoff.as_ref()
    }
    fn set_ask(&mut self, a: Option<HandoffAsk>) {
        self.handoff = a;
    }
    fn queue_context(&mut self, text: &str) {
        crate::ui::Pane::queue_context(self, text);
    }
    const NUMBERED: bool = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Account;
    use crate::ui::{AskKind, Pane};

    fn session() -> Session {
        let a = Account { name: "personal".into(), config_dir: None, work: false };
        Session::new(a, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}))
    }

    fn ask(id: u64, kind: AskKind) -> HandoffAsk {
        HandoffAsk { id, kind, question: format!("▌ {id}?"), body: String::new(), options: vec!["Yes".into(), "No".into()], sel: 0, tints: vec![None, None] }
    }

    /// A window's tab on a host (`hosted`) or of its own.
    fn pane(hosted: bool) -> Pane {
        let mut s = session();
        s.hosted = hosted.then_some(true);
        Pane::bare(s, std::sync::Arc::new(|| {}))
    }

    #[test]
    fn a_hosts_question_is_shown_in_its_tab_and_goes_when_its_host_says() {
        let mut p = pane(true);
        p.s.events.push(Event::Ask(Some(ask(1, AskKind::Out))));
        assert!(take(&mut p, true).is_empty());
        assert!(p.host_ask && p.handoff.as_ref().is_some_and(|a| a.id == 1));
        // The next one (its answer, to let back) in its place; then none.
        p.s.events.push(Event::Ask(Some(ask(2, AskKind::Back))));
        take(&mut p, true);
        assert!(p.handoff.as_ref().is_some_and(|a| a.id == 2 && a.kind == AskKind::Back));
        p.s.events.push(Event::Ask(None));
        take(&mut p, true);
        assert!(p.handoff.is_none() && !p.host_ask && p.host_q.is_none());
        // Answered here: gone at once (the host says what's next).
        p.s.events.push(Event::Ask(Some(ask(3, AskKind::Out))));
        take(&mut p, true);
        answered(&mut p);
        assert!(p.handoff.is_none() && !p.host_ask && p.host_q.is_none());
    }

    #[test]
    fn a_hosts_question_waits_for_one_asked_here_and_never_replaces_it() {
        let mut p = pane(true);
        // A /send of the user's asking where to, here.
        p.handoff = Some(ask(10, AskKind::Out));
        p.s.events.push(Event::Ask(Some(ask(1, AskKind::Out))));
        take(&mut p, true);
        assert!(p.handoff.as_ref().is_some_and(|a| a.id == 10) && !p.host_ask, "the one asked here stays");
        // Answered: the host's comes up.
        p.handoff = None;
        take(&mut p, false);
        assert!(p.host_ask && p.handoff.as_ref().is_some_and(|a| a.id == 1));
        // Its host's gone meanwhile: nothing of it is left.
        p.handoff = Some(ask(11, AskKind::Back));
        p.host_ask = false;
        p.s.events.push(Event::Ask(None));
        take(&mut p, true);
        assert!(p.handoff.as_ref().is_some_and(|a| a.id == 11) && p.host_q.is_none());
    }

    #[test]
    fn a_tab_waited_on_is_shown_only_to_who_is_looking_and_not_typing() {
        // A window's own tab: its own tab in front.
        let mut p = pane(false);
        p.s.events.push(Event::Waiting(5));
        assert_eq!(take(&mut p, true), vec![Follow::Show(5)]);
        // Not in front (another tab, the window not focused, a page over it): nothing moves.
        p.s.events.push(Event::Waiting(5));
        assert!(take(&mut p, false).is_empty());
        // Typing there: what they type stays where it is.
        p.ed.insert("half a thought");
        p.s.events.push(Event::Waiting(5));
        assert!(take(&mut p, true).is_empty());
        // A host's tab: its host's tab opened in front; opened for it, behind (a window's own tab
        // opened its own already).
        let mut h = pane(true);
        h.s.events.extend([Event::Opened(7), Event::Waiting(7)]);
        assert_eq!(take(&mut h, true), vec![Follow::Open(7, false), Follow::Open(7, true)]);
        let mut own = pane(false);
        own.s.events.push(Event::Opened(7));
        assert!(take(&mut own, true).is_empty() && own.s.events.is_empty());
    }

    #[test]
    fn what_a_hosts_tab_is_told_goes_to_its_windows_and_is_shown_there_as_here() {
        let mut host = session();
        host.log = Some(Vec::new());
        let ask =
            HandoffAsk { id: 7, kind: AskKind::Out, question: "▌ Send it?".into(), body: "the task".into(), options: vec!["Send".into(), "Don't".into()], sel: 0, tints: vec![Some(true), None] };
        host.tell(Event::Note(Kind::Sys, "⇄ sent".into()));
        host.tell(Event::Notice("Handoff waiting".into(), "▌ Send it?".into()));
        host.tell(Event::Ask(Some(ask)));
        host.tell(Event::Opened(4));
        host.tell(Event::Waiting(4));
        let wire: Vec<Event> = host.log.take().unwrap().into_iter().map(|e| serde_json::from_value(e["tell"].clone()).unwrap()).collect();
        assert_eq!(wire.len(), 5);
        // A window showing it then: the same, as its own.
        let mut win = session();
        for e in wire.clone() {
            win.told(e, false);
        }
        assert!(win.blocks.iter().any(|b| b.kind == Kind::Sys && b.text == "⇄ sent"));
        assert!(win.attention && win.notice.as_ref().is_some_and(|n| n.0 == "Handoff waiting"));
        assert!(matches!(win.events.as_slice(), [Event::Ask(Some(a)), Event::Opened(4), Event::Waiting(4)] if a.id == 7 && a.body == "the task"));
        // One opening it later: its notes and the question still waiting, but nothing pops up, and
        // no tab opens or comes to the front.
        let mut late = session();
        for e in wire {
            late.told(e, true);
        }
        assert!(late.blocks.iter().any(|b| b.text == "⇄ sent"));
        assert!(!late.attention && late.notice.is_none());
        assert!(matches!(late.events.as_slice(), [Event::Ask(Some(_))]));
    }
}
