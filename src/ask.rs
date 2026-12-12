//! Claude's multiple-choice questions (the AskUserQuestion tool). The engine asks for them as a
//! permission request (`can_use_tool`, `requires_user_interaction`); the answer goes back as the
//! allowed input with an `answers` object: question text → the chosen label, labels joined with
//! ", " for a multi-select, or what was typed under "Other". "[No preference]" tells Claude a
//! question went unanswered.
//!
//! This is the state and the keys; ui.rs draws it in the prompt panel.

use serde_json::{Value, json};

pub const NO_ANSWER: &str = "[No preference]";
/// What Claude reads when the questions are closed without an answer.
pub const DISMISSED: &str = "The user closed the question without answering. Don't assume an answer; ask in chat if you still need one.";

#[derive(Clone, Debug, PartialEq)]
pub struct Opt {
    pub label: String,
    pub description: String,
    /// Shown while the option is highlighted (markdown).
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub question: String,
    /// A short chip ("Auth method"); the question itself when Claude gave none.
    pub header: String,
    pub multi: bool,
    pub options: Vec<Opt>,
}

/// A row of the page shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Option(usize),
    /// Type your own answer.
    Other,
    /// A multi-select's "done with this one".
    Next,
    /// The review page's.
    Submit,
    Dismiss,
}

/// What a key did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Stay,
    Submit,
    Dismiss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum In {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Esc,
    Backspace,
}

#[derive(Clone, Debug)]
pub struct Ask {
    /// The permission request it answers.
    pub key: String,
    pub qs: Vec<Question>,
    /// The page shown: a question, or `qs.len()` for the review (only with several questions).
    pub cur: usize,
    /// The highlighted row on each page.
    pub sel: Vec<usize>,
    pub picked: Vec<Vec<bool>>,
    /// Typed "Other" answers, and whether each is chosen.
    pub other: Vec<String>,
    pub other_on: Vec<bool>,
    pub done: Vec<bool>,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

impl Ask {
    /// From the tool's input; None if it holds no question.
    pub fn parse(key: &str, input: &Value) -> Option<Ask> {
        let qs: Vec<Question> = input
            .get("questions")
            .and_then(Value::as_array)?
            .iter()
            .filter_map(|q| {
                let question = s(q, "question");
                if question.is_empty() {
                    return None;
                }
                let options = q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|o| Opt { label: s(o, "label"), description: s(o, "description"), preview: s(o, "preview") }).filter(|o| !o.label.is_empty()).collect())
                    .unwrap_or_default();
                let header = s(q, "header");
                Some(Question { header: if header.is_empty() { question.clone() } else { header }, question, multi: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false), options })
            })
            .collect();
        if qs.is_empty() {
            return None;
        }
        let n = qs.len();
        Some(Ask {
            key: key.to_string(),
            picked: qs.iter().map(|q| vec![false; q.options.len()]).collect(),
            qs,
            cur: 0,
            sel: vec![0; n + 1],
            other: vec![String::new(); n],
            other_on: vec![false; n],
            done: vec![false; n],
        })
    }

    pub fn review(&self) -> bool {
        self.cur >= self.qs.len()
    }

    /// The pages along the top: each question's header, and the review.
    pub fn tabs(&self) -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> = self.qs.iter().zip(&self.done).map(|(q, d)| (q.header.clone(), *d)).collect();
        if self.qs.len() > 1 {
            v.push(("Submit".into(), false));
        }
        v
    }

    pub fn rows(&self) -> Vec<Row> {
        if self.review() {
            return vec![Row::Submit, Row::Dismiss];
        }
        let q = &self.qs[self.cur];
        let mut v: Vec<Row> = (0..q.options.len()).map(Row::Option).collect();
        v.push(Row::Other);
        if q.multi {
            v.push(Row::Next);
        }
        v
    }

    pub fn row(&self) -> Row {
        let rows = self.rows();
        rows[self.sel[self.cur].min(rows.len() - 1)]
    }

    /// Typed text goes to "Other" while it's highlighted.
    pub fn typing(&self) -> bool {
        self.row() == Row::Other
    }

    /// The label shown for a row, and the dim note after it.
    pub fn label(&self, r: Row) -> (String, String) {
        let multi = !self.review() && self.qs[self.cur].multi;
        let mark = |on: bool| {
            if !multi {
                ""
            } else if on {
                "[✓] "
            } else {
                "[ ] "
            }
        };
        match r {
            Row::Option(i) => {
                let o = &self.qs[self.cur].options[i];
                (format!("{}{}", mark(self.picked[self.cur][i]), o.label), o.description.clone())
            }
            Row::Other => {
                let t = &self.other[self.cur];
                let on = self.other_on[self.cur] && !t.is_empty();
                if t.is_empty() && !self.typing() { (format!("{}Other", mark(false)), "type your own answer".into()) } else { (format!("{}Other: {t}", mark(on)), String::new()) }
            }
            Row::Next => (
                if self.cur + 1 < self.qs.len() {
                    "Next question →".into()
                } else if self.qs.len() > 1 {
                    "Review answers →".into()
                } else {
                    "Submit".into()
                },
                String::new(),
            ),
            Row::Submit => ("Submit answers".into(), String::new()),
            Row::Dismiss => ("Don't answer".into(), "Claude is told you closed it".into()),
        }
    }

    /// What the review page lists, and the answers sent: question → answer.
    pub fn answer_of(&self, i: usize) -> Option<String> {
        let q = &self.qs[i];
        let mut parts: Vec<String> = q.options.iter().zip(&self.picked[i]).filter(|(_, p)| **p).map(|(o, _)| o.label.clone()).collect();
        let t = self.other[i].trim();
        if self.other_on[i] && !t.is_empty() {
            parts.push(t.to_string());
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    pub fn answers(&self) -> Value {
        let mut m = serde_json::Map::new();
        for (i, q) in self.qs.iter().enumerate() {
            m.insert(q.question.clone(), json!(self.answer_of(i).unwrap_or_else(|| NO_ANSWER.into())));
        }
        Value::Object(m)
    }

    /// The tool's input with the answers added.
    pub fn answered_input(&self, input: &Value) -> Value {
        let mut v = input.clone();
        if let Some(o) = v.as_object_mut() {
            o.insert("answers".into(), self.answers());
        }
        v
    }

    /// The highlighted option's preview, if it has one.
    pub fn preview(&self) -> &str {
        match (self.review(), self.row()) {
            (false, Row::Option(i)) => &self.qs[self.cur].options[i].preview,
            _ => "",
        }
    }

    fn go(&mut self, page: usize) {
        self.cur = page.min(self.tabs().len() - 1);
    }

    /// After answering a page: the next unanswered question, else the review, else submit.
    fn advance(&mut self) -> Step {
        if self.qs.len() == 1 {
            return Step::Submit;
        }
        let n = self.qs.len();
        match (1..=n).map(|k| (self.cur + k) % n).find(|&i| !self.done[i]) {
            Some(i) => self.cur = i,
            None => self.cur = n,
        }
        Step::Stay
    }

    pub fn key(&mut self, k: In) -> Step {
        let n = self.rows().len();
        let c = self.cur;
        match k {
            In::Up => self.sel[c] = (self.sel[c] + n - 1) % n,
            In::Down => self.sel[c] = (self.sel[c] + 1) % n,
            In::Left => self.go(self.cur.saturating_sub(1)),
            In::Right => self.go(self.cur + 1),
            In::Esc => return Step::Dismiss,
            In::Backspace => {
                if self.typing() {
                    self.other[self.cur].pop();
                }
            }
            In::Enter => return self.activate(),
        }
        Step::Stay
    }

    /// Enter (or a click, or a number) on the highlighted row.
    pub fn activate(&mut self) -> Step {
        let c = self.cur;
        match self.row() {
            Row::Submit => return Step::Submit,
            Row::Dismiss => return Step::Dismiss,
            Row::Next => {
                self.done[c] = true;
                return self.advance();
            }
            Row::Option(i) if self.qs[c].multi => self.picked[c][i] ^= true,
            Row::Option(i) => {
                self.picked[c] = vec![false; self.picked[c].len()];
                self.picked[c][i] = true;
                self.other_on[c] = false;
                self.done[c] = true;
                return self.advance();
            }
            Row::Other if self.other[c].trim().is_empty() => {}
            Row::Other if self.qs[c].multi => self.other_on[c] ^= true,
            Row::Other => {
                self.picked[c] = vec![false; self.picked[c].len()];
                self.other_on[c] = true;
                self.done[c] = true;
                return self.advance();
            }
        }
        Step::Stay
    }

    /// Typed text: into "Other" while it's highlighted, else a number picks that row.
    pub fn text(&mut self, t: &str) -> Step {
        if self.typing() {
            let c = self.cur;
            self.other[c].push_str(&t.replace(['\n', '\r'], " "));
            if self.qs[c].multi {
                self.other_on[c] = true;
            }
            return Step::Stay;
        }
        if self.qs.get(self.cur).is_some_and(|q| q.multi) && t == " " {
            return self.activate();
        }
        if let Ok(d) = t.trim().parse::<usize>()
            && (1..=self.rows().len()).contains(&d)
        {
            self.sel[self.cur] = d - 1;
            return self.activate();
        }
        Step::Stay
    }

    /// A click on a row: highlight it and use it.
    pub fn click(&mut self, row: usize) -> Step {
        if row < self.rows().len() {
            self.sel[self.cur] = row;
            if self.row() != Row::Other {
                return self.activate();
            }
        }
        Step::Stay
    }
}

/// The question(s) of an AskUserQuestion input, for the transcript's tool line.
pub fn summary(input: &Value) -> String {
    let qs: Vec<String> = input.get("questions").and_then(Value::as_array).map(|a| a.iter().map(|q| s(q, "question")).filter(|q| !q.is_empty()).collect()).unwrap_or_default();
    match qs.len() {
        0 => String::new(),
        1 => qs[0].clone(),
        n => format!("{n} questions"),
    }
}

/// The answers in the tool's result (`The user answered: "Q"="A", "Q2"="B". Read …`), as pairs.
pub fn parse_result(text: &str) -> Option<Vec<(String, String)>> {
    let rest = text.split_once("answered:")?.1;
    let mut out = Vec::new();
    let b = rest.as_bytes();
    let mut i = 0;
    // "…"="…" pairs; a quote inside is escaped as \".
    let quoted = |i: &mut usize| -> Option<String> {
        while *i < b.len() && b[*i] == b' ' {
            *i += 1;
        }
        if b.get(*i) != Some(&b'"') {
            return None;
        }
        *i += 1;
        let start = *i;
        while *i < b.len() && !(b[*i] == b'"' && b[*i - 1] != b'\\') {
            *i += 1;
        }
        let v = rest.get(start..*i)?.replace("\\\"", "\"");
        *i += 1;
        Some(v)
    };
    loop {
        let Some(q) = quoted(&mut i) else { break };
        if b.get(i) != Some(&b'=') {
            break;
        }
        i += 1;
        let Some(a) = quoted(&mut i) else { break };
        out.push((q, a));
        if b.get(i) == Some(&b',') {
            i += 1;
        } else {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> Ask {
        let input = json!({"questions": [
            {"question": "Which colour?", "header": "Colour", "multiSelect": false, "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool", "preview": "# blue"}]},
            {"question": "Which sizes?", "header": "Sizes", "multiSelect": true, "options": [{"label": "S"}, {"label": "M"}, {"label": "L"}]},
        ]});
        Ask::parse("r1", &input).unwrap()
    }

    #[test]
    fn one_question_answers_with_the_label_at_once() {
        let mut a = Ask::parse("r", &json!({"questions": [{"question": "Q?", "options": [{"label": "A"}, {"label": "B"}]}]})).unwrap();
        assert_eq!(a.tabs(), vec![("Q?".to_string(), false)]);
        a.key(In::Down);
        assert_eq!(a.key(In::Enter), Step::Submit);
        assert_eq!(a.answers(), json!({"Q?": "B"}));
        let sent = a.answered_input(&json!({"questions": []}));
        assert_eq!(sent["answers"]["Q?"], "B");
    }

    #[test]
    fn several_questions_walk_through_to_a_review() {
        let mut a = two();
        assert_eq!(a.tabs().len(), 3);
        a.key(In::Down);
        assert_eq!(a.preview(), "# blue");
        assert_eq!(a.key(In::Enter), Step::Stay);
        assert_eq!(a.cur, 1, "on to the next question");
        // Multi-select: Enter and Space toggle, Next finishes.
        assert_eq!(a.rows(), vec![Row::Option(0), Row::Option(1), Row::Option(2), Row::Other, Row::Next]);
        a.key(In::Enter);
        a.key(In::Down);
        a.key(In::Down);
        a.text(" ");
        assert_eq!(a.label(Row::Option(2)).0, "[✓] L");
        // Other: typed while highlighted, counted once there's text.
        a.key(In::Down);
        assert!(a.typing());
        a.text("XL");
        a.text("2");
        a.key(In::Backspace);
        a.key(In::Down);
        assert_eq!(a.key(In::Enter), Step::Stay);
        assert!(a.review());
        assert_eq!(a.answers(), json!({"Which colour?": "Blue", "Which sizes?": "S, L, XL"}));
        assert_eq!(a.key(In::Enter), Step::Submit);
    }

    #[test]
    fn unanswered_questions_say_so_and_esc_dismisses() {
        let mut a = two();
        a.key(In::Right);
        a.key(In::Right);
        assert!(a.review());
        assert_eq!(a.answers(), json!({"Which colour?": NO_ANSWER, "Which sizes?": NO_ANSWER}));
        assert_eq!(a.key(In::Esc), Step::Dismiss);
        // A number picks that row (not while typing an answer).
        let mut b = two();
        assert_eq!(b.text("2"), Step::Stay);
        assert_eq!(b.answer_of(0).as_deref(), Some("Blue"));
        b.go(0);
        b.sel[0] = 2;
        b.text("7");
        assert_eq!(b.other[0], "7");
        assert_eq!(b.key(In::Enter), Step::Stay);
        assert_eq!(b.answer_of(0).as_deref(), Some("7"));
    }

    #[test]
    fn the_result_reads_back_as_pairs() {
        let t = "The user answered: \"Which colour do you prefer?\"=\"blue\", \"Say \\\"hi\\\"?\"=\"yes, twice\". Read the answers carefully";
        assert_eq!(parse_result(t), Some(vec![("Which colour do you prefer?".into(), "blue".into()), ("Say \"hi\"?".into(), "yes, twice".into())]));
        assert_eq!(parse_result("something else"), None);
        assert_eq!(summary(&json!({"questions": [{"question": "Q?"}]})), "Q?");
    }
}
