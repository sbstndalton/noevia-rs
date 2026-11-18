//! What a message asks for, read with fixed rules: the task type, how hard it is, and whether the
//! rules could tell at all. No model call, no regular expression: one pass over at most
//! [`SCAN_BYTES`] of the message builds a lower-case word line, and fixed phrase lists are looked up
//! in it, so the work is bounded whatever the message holds. The message is never kept or logged.
//!
//! When the rules cannot tell (`sure == false`: no cue of any list, and not a short message), the
//! caller may pass the decision model's verdict as a [`Hint`]; a message the rules can read ignores
//! the hint.

use crate::table::{Difficulty, Task};

/// How much of a message the rules read. Its full length still counts.
pub const SCAN_BYTES: usize = 16 * 1024;

/// The decision model's verdict, where one was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Fast,
    Smart,
    Code,
}

/// The rules' reading of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Class {
    pub task: Task,
    pub difficulty: Difficulty,
    /// A rule named the task or the difficulty; `false`: nothing did, the reading is the default.
    pub sure: bool,
    /// The reading is the caller's [`Hint`], because the rules could not tell.
    pub hinted: bool,
}

const CODE_STRONG: &[&str] = &[
    " function ",
    " functions ",
    " regex ",
    " sql ",
    " refactor ",
    " refactoring ",
    " debug ",
    " debugging ",
    " compile ",
    " compiler ",
    " compiles ",
    " traceback ",
    " stack trace ",
    " stacktrace ",
    " exception ",
    " segfault ",
    " python ",
    " javascript ",
    " typescript ",
    " golang ",
    " bash ",
    " html ",
    " css ",
    " json ",
    " yaml ",
    " endpoint ",
    " unit test ",
    " unit tests ",
    " null pointer ",
    " syntax error ",
    " algorithm ",
    " c++ ",
    " c# ",
    " npm ",
    " cargo ",
    " dockerfile ",
    " makefile ",
    " stdout ",
    " mutex ",
    " codebase ",
    " source code ",
    " pull request ",
    " kotlin ",
    " powershell ",
    " shell script ",
    " sql query ",
    " api call ",
    " type error ",
    " typeerror ",
    " runtime error ",
    " borrow checker ",
    " recursion ",
    " recursive ",
    " linked list ",
    " hash map ",
    " hashmap ",
    " big o ",
];
const CODE_WEAK: &[&str] = &[
    " code ",
    " class ",
    " method ",
    " variable ",
    " loop ",
    " array ",
    " bug ",
    " script ",
    " program ",
    " git ",
    " docker ",
    " java ",
    " rust ",
    " query ",
    " api ",
    " database ",
    " migration ",
    " async ",
    " thread ",
    " string ",
    " integer ",
    " library ",
    " framework ",
    " server ",
    " error ",
    " implement ",
    " parse ",
    " parser ",
    " schema ",
    " terminal ",
];
const CODE_MARKS: &[&str] = &[
    "();", "=>", "==", "!=", "->", "::", "</", "/>", "#include", "def ", "fn ", "console.", "){",
    ") {", "};", "[]", "&&", "||",
];
const CODE_HARD: &[&str] = &[
    " refactor ",
    " refactoring ",
    " architecture ",
    " optimize ",
    " optimise ",
    " concurrency ",
    " race condition ",
    " deadlock ",
    " memory leak ",
    " design pattern ",
    " performance ",
    " scalable ",
    " scalability ",
    " migrate ",
    " complexity ",
    " thread safe ",
    " distributed ",
    " from scratch ",
    " production ready ",
    " security review ",
    " code review ",
];
const REASONING: &[&str] = &[
    " prove ",
    " proof ",
    " derive ",
    " calculate ",
    " compute ",
    " solve ",
    " equation ",
    " equations ",
    " probability ",
    " integral ",
    " derivative ",
    " theorem ",
    " how many ",
    " how long ",
    " how much ",
    " how far ",
    " how fast ",
    " logic ",
    " logical ",
    " puzzle ",
    " percent ",
    " percentage ",
    " ratio ",
    " average ",
    " mean ",
    " median ",
    " per hour ",
    " interest rate ",
    " compound interest ",
    " deduce ",
    " infer ",
    " estimate ",
    " convert ",
];
/// A unit beside two or more numbers: a quantity question.
const QUANTITY: &[&str] = &[
    " km ",
    " mph ",
    " kg ",
    " miles ",
    " hours ",
    " minutes ",
    " seconds ",
    " meters ",
    " metres ",
    " dollars ",
    " euros ",
    " liters ",
    " litres ",
    " years ",
    " months ",
    " days ",
    " grams ",
    " degrees ",
    " cm ",
    " mm ",
];
const KNOWLEDGE: &[&str] = &[
    " explain ",
    " what is ",
    " what's ",
    " whats ",
    " what are ",
    " what does ",
    " what was ",
    " who is ",
    " who was ",
    " why ",
    " how does ",
    " how do ",
    " how to ",
    " how can ",
    " compare ",
    " difference between ",
    " summarize ",
    " summarise ",
    " summary ",
    " define ",
    " definition ",
    " history of ",
    " describe ",
    " tell me about ",
    " meaning of ",
    " translate ",
    " when did ",
    " when was ",
    " where is ",
    " which ",
    " overview ",
    " recommend ",
    " advice ",
    " rewrite ",
    " proofread ",
];
const CREATIVE_NOUN: &[&str] = &[
    " poem ",
    " haiku ",
    " limerick ",
    " story ",
    " song ",
    " lyrics ",
    " joke ",
    " rhyme ",
    " slogan ",
    " tagline ",
    " fairy tale ",
    " screenplay ",
    " dialogue ",
    " sonnet ",
    " riddle ",
    " toast ",
    " novel ",
    " fiction ",
    " character ",
    " plot ",
];
const CREATIVE_VERB: &[&str] = &[
    " write ",
    " compose ",
    " create ",
    " make ",
    " give ",
    " tell ",
    " invent ",
    " imagine ",
    " draft ",
];
const CHAT: &[&str] = &[
    " hi ",
    " hello ",
    " hey ",
    " thanks ",
    " thank you ",
    " good morning ",
    " good night ",
    " good evening ",
    " how are you ",
    " bye ",
    " goodbye ",
    " ok ",
    " okay ",
    " yes ",
    " no ",
    " lol ",
    " cool ",
    " great ",
    " nice ",
    " sorry ",
    " please ",
    " cheers ",
];
const HARD: &[&str] = &[
    " step by step ",
    " in detail ",
    " detailed ",
    " thorough ",
    " thoroughly ",
    " comprehensive ",
    " deep dive ",
    " prove ",
    " derive ",
    " analyze ",
    " analyse ",
    " analysis ",
    " trade offs ",
    " tradeoffs ",
    " pros and cons ",
    " strategy ",
    " evaluate ",
    " critique ",
    " essay ",
    " report ",
    " rigorous ",
    " in depth ",
    " design ",
    " plan ",
    " roadmap ",
    " carefully ",
    " exhaustive ",
    " business case ",
    " proposal ",
];
const SIMPLE_ASK: &[&str] = &[
    " count ",
    " list ",
    " spell ",
    " joke ",
    " haiku ",
    " limerick ",
    " short ",
    " quick ",
    " briefly ",
    " brief ",
    " one word ",
    " one line ",
    " one sentence ",
    " tl dr ",
    " tldr ",
];
const LENGTH_UNITS: &[&str] = &["word", "words", "paragraph", "paragraphs", "page", "pages"];

/// What one pass over the message found.
struct Scan {
    /// The words, lower case, one space between and around them.
    line: String,
    words: usize,
    numbers: usize,
    questions: usize,
    list_items: usize,
    fence: bool,
    fence_lines: usize,
    diff: bool,
    marks: usize,
    math: bool,
    /// An asked length: over 300 words, 3 paragraphs or a page.
    long_ask: bool,
    short_ask: bool,
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '\'' | '+' | '#')
}

fn scan(message: &str) -> Scan {
    let mut end = message.len().min(SCAN_BYTES);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    let text = message.get(..end).unwrap_or("");
    let mut s = Scan {
        line: String::with_capacity(text.len() + 2),
        words: 0,
        numbers: 0,
        questions: 0,
        list_items: 0,
        fence: text.contains("```"),
        fence_lines: 0,
        diff: false,
        marks: 0,
        math: false,
        long_ask: false,
        short_ask: false,
    };
    s.line.push(' ');
    let mut in_fence = false;
    for raw in text.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let t = raw.trim_start();
        if t.starts_with("```") {
            in_fence = !in_fence;
        } else if in_fence {
            s.fence_lines += 1;
        }
        if ["diff --git", "@@ -", "+++ b/"]
            .iter()
            .any(|p| raw.starts_with(p))
        {
            s.diff = true;
        }
        let mut head = t.chars();
        let first = head.next();
        let second = head.next();
        let bullet = matches!(first, Some('-' | '*' | '•')) && second == Some(' ');
        let numbered = first.is_some_and(|c| c.is_ascii_digit())
            && t.trim_start_matches(|c: char| c.is_ascii_digit())
                .starts_with(['.', ')']);
        if bullet || numbered {
            s.list_items += 1;
        }
    }
    s.marks = CODE_MARKS.iter().filter(|m| text.contains(*m)).count()
        + usize::from(text.matches(['{', '}', ';']).count() >= 4);
    s.questions = text.matches('?').count();
    let mut word = String::new();
    let mut last_number: Option<u32> = None;
    let mut prev_digit_then_op = false;
    let mut prev: Option<char> = None;
    let flush = |word: &mut String, s: &mut Scan, last_number: &mut Option<u32>| {
        if word.is_empty() {
            return;
        }
        s.words += 1;
        let digits = word.chars().all(|c| c.is_ascii_digit());
        if word.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            s.numbers += 1;
        }
        if let Some(n) = *last_number {
            if LENGTH_UNITS.contains(&word.as_str()) {
                let per = if word.starts_with("word") {
                    1
                } else if word.starts_with("paragraph") {
                    100
                } else {
                    300
                };
                if n.saturating_mul(per) >= 300 {
                    s.long_ask = true;
                } else {
                    s.short_ask = true;
                }
            }
        }
        *last_number = if digits { word.parse().ok() } else { None };
        s.line.push_str(word);
        s.line.push(' ');
        word.clear();
    };
    for c in text.chars() {
        if word_char(c) {
            if prev_digit_then_op && c.is_ascii_digit() {
                s.math = true;
            }
            word.extend(c.to_lowercase());
        } else {
            flush(&mut word, &mut s, &mut last_number);
        }
        // A digit, then an operator (spaces between do not matter), then a digit: arithmetic.
        if matches!(c, '+' | '*' | '/' | '^' | '=' | '×' | '÷') {
            prev_digit_then_op = prev.is_some_and(|p| p.is_ascii_digit());
        } else if !c.is_whitespace() {
            prev_digit_then_op = false;
            prev = Some(c);
        }
    }
    flush(&mut word, &mut s, &mut last_number);
    s
}

fn hits(line: &str, list: &[&str]) -> usize {
    list.iter().filter(|p| line.contains(*p)).count()
}

/// Reads a message. `hint` only counts when the rules cannot tell.
pub fn classify(message: &str, hint: Option<Hint>) -> Class {
    let s = scan(message);
    let line = s.line.as_str();
    let code_strong = hits(line, CODE_STRONG);
    let code_weak = hits(line, CODE_WEAK);
    let reasoning = hits(line, REASONING);
    let knowledge = hits(line, KNOWLEDGE);
    let creative_noun = hits(line, CREATIVE_NOUN);
    let creative_verb = hits(line, CREATIVE_VERB);
    let chat = hits(line, CHAT);
    let hard = hits(line, HARD);
    let simple_ask = hits(line, SIMPLE_ASK);

    let code_shown = s.fence || s.diff || s.marks >= 2;
    let coding =
        code_shown || code_strong >= 1 || code_weak >= 2 || (code_weak >= 1 && s.marks >= 1);
    let creative = creative_noun >= 1 && (creative_verb >= 1 || s.words <= 12);
    let reasons = reasoning >= 1 || s.math || (s.numbers >= 2 && hits(line, QUANTITY) >= 1);

    let task = if creative && !code_shown && code_strong + code_weak <= 1 {
        Some(Task::Creative)
    } else if coding {
        Some(Task::Coding)
    } else if reasons {
        Some(Task::Reasoning)
    } else if knowledge >= 1 {
        Some(Task::Knowledge)
    } else if chat >= 1 || (1..=6).contains(&s.words) {
        Some(Task::Chat)
    } else {
        None
    };

    let is_hard = hard >= 1
        || s.long_ask
        || s.questions >= 3
        || s.list_items >= 3
        || s.fence_lines >= 40
        || (task == Some(Task::Coding) && hits(line, CODE_HARD) >= 1)
        || (task == Some(Task::Reasoning) && (reasoning >= 2 || s.numbers >= 5))
        || (matches!(task, Some(Task::Coding | Task::Reasoning)) && message.len() > 4000);
    let single_line = !message.trim().contains('\n');
    let is_simple = !is_hard
        && single_line
        && match task {
            Some(Task::Chat) => s.words <= 12,
            Some(Task::Creative) => s.words <= 30 && (simple_ask >= 1 || s.short_ask),
            Some(Task::Knowledge) => {
                knowledge <= 1 && (s.words <= 12 || (s.words <= 30 && simple_ask >= 1))
            }
            Some(Task::Reasoning) => {
                s.words <= 30 && simple_ask >= 1 && !s.math && s.numbers == 0 && reasoning == 0
            }
            Some(Task::Coding) | None => false,
        };
    let difficulty = if is_hard {
        Difficulty::Hard
    } else if is_simple {
        Difficulty::Simple
    } else {
        Difficulty::Standard
    };

    match (task, hint) {
        (Some(task), _) => Class {
            task,
            difficulty,
            sure: true,
            hinted: false,
        },
        // A hard cue with no task named: general, and hard.
        (None, _) if is_hard => Class {
            task: Task::Chat,
            difficulty,
            sure: true,
            hinted: false,
        },
        (None, Some(hint)) => {
            let (task, difficulty) = match hint {
                Hint::Fast => (Task::Chat, Difficulty::Simple),
                Hint::Smart => (Task::Chat, Difficulty::Hard),
                Hint::Code => (Task::Coding, Difficulty::Standard),
            };
            Class {
                task,
                difficulty,
                sure: false,
                hinted: true,
            }
        }
        (None, None) => Class {
            task: Task::Chat,
            difficulty: Difficulty::Standard,
            sure: false,
            hinted: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(m: &str) -> (Task, Difficulty, bool) {
        let c = classify(m, None);
        (c.task, c.difficulty, c.sure)
    }

    #[test]
    fn greetings_and_short_messages_are_simple_chat() {
        assert_eq!(read("hi there"), (Task::Chat, Difficulty::Simple, true));
        assert_eq!(
            read("Thanks, that helped!"),
            (Task::Chat, Difficulty::Simple, true)
        );
    }

    #[test]
    fn code_is_named_by_a_fence_a_diff_or_its_words() {
        assert_eq!(
            read("```\nlet x = 1;\n```\nwhat does this do").0,
            Task::Coding
        );
        assert_eq!(read("@@ -1,2 +1,2 @@\n-a\n+b").0, Task::Coding);
        assert_eq!(
            read("Write a python function that reverses a list").0,
            Task::Coding
        );
        assert_eq!(
            read("Refactor this module for concurrency and explain the trade offs").1,
            Difficulty::Hard
        );
    }

    #[test]
    fn a_poem_about_a_language_is_still_creative() {
        assert_eq!(read("Write a short poem about python").0, Task::Creative);
        assert_eq!(
            read("Write a short poem about python").1,
            Difficulty::Simple
        );
    }

    #[test]
    fn arithmetic_and_several_numbers_are_reasoning() {
        assert_eq!(read("what is 12 * 7").0, Task::Reasoning);
        assert_eq!(
            read("A train leaves at 9 going 80 km/h, another at 10 going 100 km/h, when do they meet after 300 km and 2 stops"),
            (Task::Reasoning, Difficulty::Hard, true)
        );
    }

    #[test]
    fn an_asked_length_sets_the_difficulty() {
        assert_eq!(
            read("Write a 600 words essay on rivers").1,
            Difficulty::Hard
        );
        assert_eq!(
            read("Explain rivers in 50 words, briefly").1,
            Difficulty::Simple
        );
    }

    #[test]
    fn no_cue_is_unsure_and_takes_the_hint() {
        let m = "Ich brauche heute etwas Unterstützung bei einer längeren Angelegenheit bitte sehr";
        assert_eq!(read(m), (Task::Chat, Difficulty::Standard, false));
        let c = classify(m, Some(Hint::Smart));
        assert_eq!(
            (c.task, c.difficulty, c.sure, c.hinted),
            (Task::Chat, Difficulty::Hard, false, true)
        );
        // A message the rules can read ignores the hint.
        assert!(!classify("hi there", Some(Hint::Smart)).hinted);
    }

    #[test]
    fn an_empty_message_is_not_read_as_anything() {
        for m in ["", "   \n ", "?!"] {
            assert_eq!(read(m), (Task::Chat, Difficulty::Standard, false), "{m:?}");
        }
    }

    #[test]
    fn the_scan_is_bounded_and_cuts_on_a_character() {
        let long = "é".repeat(SCAN_BYTES);
        let c = classify(&long, None);
        assert_eq!(c.task, Task::Chat);
        let code = format!("{}\n```\nx\n```", "a ".repeat(SCAN_BYTES));
        // The fence lies past the scanned part: not read.
        assert_ne!(classify(&code, None).task, Task::Coding);
    }
}
