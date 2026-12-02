//! Where pairing a phone stands, for Settings: the transitions, apart from
//! the app, so they can be tested.
//!
//! A code goes on offer ([`Pairing::new_code`]; the code itself lives in
//! the device store). A phone that uses it ([`Pairing::code_used`]) asks to
//! pair with six digits ([`Pairing::request`]); the user answers the prompt
//! they saw, by the id it was shown with ([`Pairing::answer`]), and the
//! connection says how it ended ([`Pairing::done`]). Every way it ends
//! without a new phone leaves the code used, so Settings says a new one is
//! needed.
//!
//! Each prompt gets an id of its own, random and never reused, which
//! Settings draws its Allow button (and its key) with. An answer carrying
//! any other id is refused and changes nothing: a prompt that replaced the
//! one the user read, between the drawing and the click, stays waiting.
//! The digits alone wouldn't do: two phones can show the same six.

use std::sync::mpsc;

use super::server::Via;

/// What Settings shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    None,
    /// A code is on offer (and not expired).
    Offered,
    /// A phone asks to pair, showing these six digits. `id`: what an
    /// answer to this prompt must name.
    Asking {
        id: String,
        name: String,
        code: String,
        /// It says it's another computer: the prompt warns what that gives it.
        computer: bool,
    },
    /// The code shown was used up without pairing a phone.
    Used,
}

/// What a phone that left after Allow is told about, in Settings.
pub const LEFT: &str = "The phone left before pairing finished. Pair it again.";

struct Prompt {
    /// The prompt's id: random, so one answer can't be aimed at the next.
    id: String,
    conn: u64,
    /// The path the phone came by.
    via: Via,
    name: String,
    code: String,
    computer: bool,
    answer: mpsc::Sender<bool>,
}

#[derive(Default)]
pub struct Pairing {
    /// The phone asking, waiting for the user.
    prompt: Option<Prompt>,
    /// The connection the user allowed, until it says how it ended.
    allowed: Option<u64>,
    used: bool,
}

impl Pairing {
    pub fn phase(&self, offered: bool) -> Phase {
        match &self.prompt {
            Some(p) => Phase::Asking {
                id: p.id.clone(),
                name: p.name.clone(),
                code: p.code.clone(),
                computer: p.computer,
            },
            None if offered => Phase::Offered,
            None if self.used => Phase::Used,
            None => Phase::None,
        }
    }

    /// Whether a new code may go on offer: not while a phone asks, as a
    /// second code would let a second phone replace the prompt the user is
    /// reading.
    pub fn can_offer(&self) -> Result<(), String> {
        if self.prompt.is_some() {
            return Err("A phone is asking to pair: allow or deny it first.".into());
        }
        Ok(())
    }

    /// A new code is going on offer.
    pub fn new_code(&mut self) -> Result<(), String> {
        self.can_offer()?;
        self.used = false;
        Ok(())
    }

    /// The code on offer was taken back (the card closed).
    pub fn cancel(&mut self) {
        self.used = false;
    }

    /// Remote access went off: any phone asking is turned away.
    pub fn off(&mut self) {
        if let Some(prompt) = self.prompt.take() {
            let _ = prompt.answer.send(false);
        }
        *self = Pairing::default();
    }

    /// An opening made with the code was answered: the code is gone.
    pub fn code_used(&mut self) {
        self.used = true;
    }

    /// A phone (or a `computer`) asks to pair. One that was asking before
    /// is turned away. The new prompt's id.
    pub fn request(
        &mut self,
        conn: u64,
        via: Via,
        name: String,
        code: String,
        computer: bool,
        answer: mpsc::Sender<bool>,
    ) -> String {
        let id = super::devices::random_hex(16);
        let prompt = Prompt { id: id.clone(), conn, via, name, code, computer, answer };
        if let Some(old) = self.prompt.replace(prompt) {
            let _ = old.answer.send(false);
        }
        id
    }

    /// The path `via` stopped: a phone asking by it is turned away, and the
    /// code it used is gone.
    pub fn path_stopped(&mut self, via: Via) {
        if let Some(prompt) = self.prompt.take_if(|p| p.via == via) {
            let _ = prompt.answer.send(false);
            self.used = true;
        }
    }

    /// Whether the device asking now says it's another computer.
    pub fn asking_computer(&self) -> bool {
        self.prompt.as_ref().is_some_and(|p| p.computer)
    }

    /// Whether the user can answer prompt `id` (the one they were shown)
    /// now: only while it's the one asking.
    pub fn can_answer(&self, id: &str) -> Result<(), String> {
        match &self.prompt {
            Some(p) if !id.is_empty() && p.id == id => Ok(()),
            Some(_) => Err("Another phone is asking now: check its digits.".into()),
            None => Err("That phone stopped waiting: pair it again.".into()),
        }
    }

    /// The user's answer to prompt `id`. Refused, changing nothing, unless
    /// that prompt is still the one asking.
    pub fn answer(&mut self, id: &str, allow: bool) -> Result<(), String> {
        self.can_answer(id)?;
        let Some(prompt) = self.prompt.take() else { return Ok(()) };
        // The connection may be gone already: `done` says so.
        let _ = prompt.answer.send(allow);
        self.allowed = allow.then_some(prompt.conn);
        self.used = !allow;
        Ok(())
    }

    /// Connection `conn` says how its pairing ended (`allowed`: the user
    /// said yes before it went). What Settings should say, if anything.
    pub fn done(&mut self, conn: u64, allowed: bool) -> Option<&'static str> {
        if self.prompt.as_ref().is_some_and(|p| p.conn == conn) {
            // Gone (or timed out) before an answer.
            self.prompt = None;
            self.used = !allowed;
            return None;
        }
        if self.allowed == Some(conn) {
            self.allowed = None;
            if !allowed {
                // Allowed, but it left first.
                self.used = true;
                return Some(LEFT);
            }
        }
        None
    }

    /// An allowed pairing couldn't finish (its Welcome couldn't be sent).
    pub fn failed(&mut self) {
        self.allowed = None;
        self.used = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A phone asks: (its answer, the prompt's id).
    fn ask(p: &mut Pairing, conn: u64, code: &str) -> (mpsc::Receiver<bool>, String) {
        let (tx, rx) = mpsc::channel();
        p.code_used();
        let id = p.request(conn, Via::Tailnet, format!("Phone {conn}"), code.into(), false, tx);
        (rx, id)
    }

    #[test]
    fn the_prompt_says_whether_a_computer_asks() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let (tx, _rx) = mpsc::channel();
        p.code_used();
        p.request(1, Via::Lan, "Mac".into(), "111 111".into(), true, tx);
        assert!(matches!(p.phase(false), Phase::Asking { computer: true, .. }));
    }

    #[test]
    fn offered_then_asking_then_allowed() {
        let mut p = Pairing::default();
        assert_eq!(p.phase(false), Phase::None);
        p.new_code().unwrap();
        assert_eq!(p.phase(true), Phase::Offered);
        let (rx, id) = ask(&mut p, 1, "111 111");
        // The code is used up the moment it's answered: no longer offered.
        assert_eq!(
            p.phase(false),
            Phase::Asking {
                id: id.clone(),
                name: "Phone 1".into(),
                code: "111 111".into(),
                computer: false
            }
        );
        p.answer(&id, true).unwrap();
        assert!(rx.recv().unwrap());
        assert_eq!(p.done(1, true), None);
        assert_eq!(p.phase(false), Phase::None);
    }

    #[test]
    fn denied_or_gone_before_an_answer_leaves_the_code_used() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let (rx, id) = ask(&mut p, 1, "111 111");
        p.answer(&id, false).unwrap();
        assert!(!rx.recv().unwrap());
        assert_eq!(p.done(1, false), None);
        assert_eq!(p.phase(false), Phase::Used);

        p.new_code().unwrap();
        let (_rx, id) = ask(&mut p, 2, "222 222");
        // The phone left, or two minutes passed.
        assert_eq!(p.done(2, false), None);
        assert_eq!(p.phase(false), Phase::Used);
        assert!(p.can_answer(&id).unwrap_err().contains("stopped waiting"));
    }

    #[test]
    fn allowed_but_gone_first_says_so() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let (_rx, id) = ask(&mut p, 1, "111 111");
        p.answer(&id, true).unwrap();
        assert_eq!(p.done(1, false), Some(LEFT));
        assert_eq!(p.phase(false), Phase::Used);
        // Allowed, then the Welcome couldn't go out.
        p.new_code().unwrap();
        let (_rx, id) = ask(&mut p, 2, "222 222");
        p.answer(&id, true).unwrap();
        assert_eq!(p.done(2, true), None);
        p.failed();
        assert_eq!(p.phase(false), Phase::Used);
    }

    #[test]
    fn an_answer_is_for_the_prompt_shown() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let (first, first_id) = ask(&mut p, 1, "111 111");
        // No second code while one asks.
        assert!(p.new_code().is_err());
        // Not the digits, nor an empty or made-up id.
        assert!(p.answer("111 111", true).is_err());
        assert!(p.answer("", true).is_err());
        // Another phone replaced the prompt between Settings drawing the
        // first and the click: the first is turned away, and the Allow drawn
        // for it doesn't admit the second, even showing the same digits.
        let (second, second_id) = ask(&mut p, 2, "111 111");
        assert_ne!(first_id, second_id);
        assert!(!first.recv().unwrap());
        assert!(p.answer(&first_id, true).unwrap_err().contains("Another phone"));
        // Nothing was answered: the second still waits, for its own Allow.
        assert!(second.try_recv().is_err());
        assert!(matches!(p.phase(false), Phase::Asking { id, .. } if id == second_id));
        // The first's connection ending changes nothing for the second.
        assert_eq!(p.done(1, false), None);
        assert!(matches!(p.phase(false), Phase::Asking { .. }));
        p.answer(&second_id, true).unwrap();
        assert!(second.recv().unwrap());
        // Answered once: the same id can't answer again.
        assert!(p.answer(&second_id, true).is_err());
    }

    #[test]
    fn a_stopped_path_turns_its_phone_away() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let (tx, rx) = mpsc::channel();
        p.code_used();
        p.request(1, Via::Lan, "Pixel".into(), "111 111".into(), false, tx);
        // The other path stopping leaves it be.
        p.path_stopped(Via::Tailnet);
        assert!(matches!(p.phase(false), Phase::Asking { .. }));
        p.path_stopped(Via::Lan);
        assert!(!rx.recv().unwrap());
        assert_eq!(p.phase(false), Phase::Used);
    }

    #[test]
    fn cancel_expiry_and_off() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        p.cancel();
        assert_eq!(p.phase(false), Phase::None);
        // Expired: no longer offered, never used.
        p.new_code().unwrap();
        assert_eq!(p.phase(false), Phase::None);
        let (rx, _) = ask(&mut p, 1, "111 111");
        p.off();
        assert!(!rx.recv().unwrap());
        assert_eq!(p.phase(false), Phase::None);
    }
}
