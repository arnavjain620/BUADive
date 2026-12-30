//! Decides when the user has finished talking.
//!
//! A fixed pause is always wrong for someone: it cuts people off while they think, and it feels slow
//! after a short command. The recognizer leaves out the final period when a sentence is not
//! finished, so the text says how long to wait.

const FRAME_MS: u64 = 32;
const RATE: usize = 16_000;
/// Frames of voice after which it is dictation and not a short command, about 4 s.
const LONG: usize = 125;

/// How far along the user seems to be, from the text heard so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    /// A whole sentence.
    Finished,
    /// It could end here, but probably goes on.
    Open,
    /// It ends in a word that needs another one, as in "open the".
    Hanging,
}

pub(crate) fn progress(text: &str) -> Progress {
    let text = text.trim();
    let last: String = text.rsplit(char::is_whitespace).next().unwrap_or_default()
        .chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let ended = text.ends_with(['.', '!', '?', '。', '؟']) && !text.ends_with("..") && !text.ends_with('…');
    match last.as_str() {
        "a" | "an" | "the" | "and" | "or" | "but" | "because" | "if" | "i" | "my" | "your" | "our" | "their"
        | "um" | "uh" | "uhm" | "umm" | "erm" | "just" => Progress::Hanging,
        // "What is this for?" is complete, "I'm looking for" is not.
        "to" | "for" | "of" | "from" | "with" | "into" | "about" | "than" | "is" | "are" | "was" | "were"
        | "too" // Also how "need to" is written when a pause follows.
            => if ended { Progress::Open } else { Progress::Hanging },
        _ if text.ends_with(',') || text.ends_with('…') || text.ends_with("..") => Progress::Hanging,
        _ if !ended || crate::steerer::is_bare_verb_request(text) => Progress::Open,
        _ => Progress::Finished,
    }
}

/// Words without case and punctuation, which change from one preview to the next.
fn spoken(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Follows one utterance.
pub(crate) struct Turn {
    /// The pause from the settings, in milliseconds.
    pause_ms: u64,
    /// How loud the user is.
    level: f32,
    pub(crate) voiced: usize,
    pub(crate) quiet: usize,
    words: String,
    /// How much audio had been recognized when the last new word appeared.
    grew_at: usize,
}

impl Turn {
    /// Frames of quiet after which it is worth decoding everything.
    pub(crate) const SETTLE: usize = 6;

    pub(crate) fn new(pause_ms: u64) -> Self {
        Self { pause_ms, level: 0., voiced: 0, quiet: 0, words: String::new(), grew_at: 0 }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.pause_ms);
    }

    /// Takes in one frame and returns whether it is the user talking. Much fainter speech is
    /// something else, such as a television across the room.
    pub(crate) fn hear(&mut self, voiced: bool, rms: f32) -> bool {
        // The first half second also contains clicks and bumps, so it can't tell how loud the user is.
        let faint = self.voiced >= 15 && rms < self.level * 0.12;
        if voiced && !faint {
            self.level = if self.voiced == 0 { rms } else { self.level + (rms - self.level) * 0.15 };
            self.voiced += 1;
            self.quiet = 0;
            return true;
        }
        if faint { self.level *= 0.99; }
        self.quiet += 1;
        false
    }

    /// Takes in the words recognized in the first `covered` samples.
    pub(crate) fn read(&mut self, text: &str, covered: usize) {
        let words = spoken(text);
        if words != self.words {
            self.words = words;
            self.grew_at = covered;
        }
    }

    /// Something that isn't words keeps sounding like a voice, such as music or a fan.
    pub(crate) fn stalled(&self, covered: usize) -> bool {
        let without = covered.saturating_sub(self.grew_at);
        without >= if self.words.is_empty() { 12 * RATE } else { RATE * 24 / 10 }
    }

    /// Whether the user is done, given the text of everything they said.
    pub(crate) fn over(&self, text: &str) -> bool {
        let percent = match progress(text) {
            _ if text.trim().is_empty() => 100,
            // Someone dictating at length stops to think between sentences.
            Progress::Finished if self.voiced > LONG => 130,
            Progress::Finished => 85,
            Progress::Open => 150,
            Progress::Hanging => 205,
        };
        self.quiet as u64 * FRAME_MS >= self.pause_ms * percent / 100
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_shows_whether_more_is_coming() {
        for text in ["Open YouTube.", "Yes.", "Yes, yes, yes, close.", "What's the best class to take next year?",
            "Turn it on.", "Close all of those.", "Stop!"]
        {
            assert_eq!(progress(text), Progress::Finished, "{text}");
        }
        for text in ["Close all of the tabs that you", "Close.", "Open", "What is this for?",
            "How many internships do I need to?"]
        {
            assert_eq!(progress(text), Progress::Open, "{text}");
        }
        for text in ["I want you to open the", "Go to my email and", "Because that's my graduation year. I",
            "um tab just to", "First,", "So...", "I need, um.", "um tab just", "Don't make a new tab, just."]
        {
            assert_eq!(progress(text), Progress::Hanging, "{text}");
        }
    }

    fn quiet_ms(text: &str) -> u64 {
        let mut turn = Turn::new(780);
        for _ in 0..20 { turn.hear(true, 0.05); }
        while !turn.over(text) { turn.hear(false, 0.001); }
        turn.quiet as u64 * FRAME_MS
    }

    #[test]
    fn a_finished_sentence_ends_sooner_than_an_unfinished_one() {
        assert!(quiet_ms("Open YouTube.") <= 700);
        assert!((1100..1250).contains(&quiet_ms("Close all of the tabs that you")));
        assert!((1550..1700).contains(&quiet_ms("I want you to open the")));
    }

    #[test]
    fn dictation_allows_time_to_think() {
        let mut turn = Turn::new(780);
        for _ in 0..200 { turn.hear(true, 0.05); }
        for _ in 0..30 { turn.hear(false, 0.001); }
        assert!(!turn.over("I want to take machine learning in the spring."));
        for _ in 0..3 { turn.hear(false, 0.001); }
        assert!(turn.over("I want to take machine learning in the spring."));
    }

    #[test]
    fn a_television_across_the_room_is_not_the_user() {
        let mut turn = Turn::new(780);
        // A loud click just before speaking must not make the user seem faint.
        assert!(turn.hear(true, 0.5));
        for _ in 0..60 { assert!(turn.hear(true, 0.04)); }
        for _ in 0..30 { assert!(!turn.hear(true, 0.003)); }
        assert!(turn.over("Open YouTube."));
        // Someone who goes on, even more softly, is heard.
        assert!(turn.hear(true, 0.015) && !turn.over("Open YouTube."));
    }

    #[test]
    fn sound_without_new_words_ends_the_turn() {
        let mut turn = Turn::new(780);
        turn.read("Open YouTube", 16_000);
        turn.read("open YouTube.", 32_000);
        assert!(!turn.stalled(48_000));
        assert!(turn.stalled(56_000));
        turn.read("Open YouTube and", 56_000);
        assert!(!turn.stalled(64_000));
        // Before the first word there may only be noise, and cutting it could cut that word.
        assert!(!Turn::new(780).stalled(100_000));
    }
}
