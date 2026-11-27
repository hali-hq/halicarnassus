//! Where pairing a phone stands, for Settings: the transitions, apart from
//! the app, so they can be tested.
//!
//! A code goes on offer ([`Pairing::new_code`]; the code itself lives in
//! the device store). A phone that uses it ([`Pairing::code_used`]) asks to
//! pair with six digits ([`Pairing::request`]); the user answers with the
//! digits they saw ([`Pairing::answer`]), and the connection says how it
//! ended ([`Pairing::done`]). Every way it ends without a new phone leaves
//! the code used, so Settings says a new one is needed.

use std::sync::mpsc;

use super::server::Via;

/// What Settings shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    None,
    /// A code is on offer (and not expired).
    Offered,
    /// A phone asks to pair, showing these six digits.
    Asking {
        name: String,
        code: String,
    },
    /// The code shown was used up without pairing a phone.
    Used,
}

/// What a phone that left after Allow is told about, in Settings.
pub const LEFT: &str = "The phone left before pairing finished. Pair it again.";

struct Prompt {
    conn: u64,
    /// The path the phone came by.
    via: Via,
    name: String,
    code: String,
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
            Some(p) => Phase::Asking { name: p.name.clone(), code: p.code.clone() },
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

    /// A phone asks to pair. One that was asking before is turned away.
    pub fn request(
        &mut self,
        conn: u64,
        via: Via,
        name: String,
        code: String,
        answer: mpsc::Sender<bool>,
    ) {
        if let Some(old) = self.prompt.replace(Prompt { conn, via, name, code, answer }) {
            let _ = old.answer.send(false);
        }
    }

    /// The path `via` stopped: a phone asking by it is turned away, and the
    /// code it used is gone.
    pub fn path_stopped(&mut self, via: Via) {
        if let Some(prompt) = self.prompt.take_if(|p| p.via == via) {
            let _ = prompt.answer.send(false);
            self.used = true;
        }
    }

    /// Whether the user can answer the phone showing `code` now.
    pub fn can_answer(&self, code: &str) -> Result<(), String> {
        match &self.prompt {
            Some(p) if p.code == code => Ok(()),
            Some(_) => Err("Another phone is asking now: check its digits.".into()),
            None => Err("That phone stopped waiting: pair it again.".into()),
        }
    }

    /// The user's answer to the phone showing `code`.
    pub fn answer(&mut self, code: &str, allow: bool) -> Result<(), String> {
        self.can_answer(code)?;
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

    fn ask(p: &mut Pairing, conn: u64, code: &str) -> mpsc::Receiver<bool> {
        let (tx, rx) = mpsc::channel();
        p.code_used();
        p.request(conn, Via::Tailnet, format!("Phone {conn}"), code.into(), tx);
        rx
    }

    #[test]
    fn offered_then_asking_then_allowed() {
        let mut p = Pairing::default();
        assert_eq!(p.phase(false), Phase::None);
        p.new_code().unwrap();
        assert_eq!(p.phase(true), Phase::Offered);
        let rx = ask(&mut p, 1, "111 111");
        // The code is used up the moment it's answered: no longer offered.
        assert_eq!(
            p.phase(false),
            Phase::Asking { name: "Phone 1".into(), code: "111 111".into() }
        );
        p.answer("111 111", true).unwrap();
        assert!(rx.recv().unwrap());
        assert_eq!(p.done(1, true), None);
        assert_eq!(p.phase(false), Phase::None);
    }

    #[test]
    fn denied_or_gone_before_an_answer_leaves_the_code_used() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let rx = ask(&mut p, 1, "111 111");
        p.answer("111 111", false).unwrap();
        assert!(!rx.recv().unwrap());
        assert_eq!(p.done(1, false), None);
        assert_eq!(p.phase(false), Phase::Used);

        p.new_code().unwrap();
        let _rx = ask(&mut p, 2, "222 222");
        // The phone left, or two minutes passed.
        assert_eq!(p.done(2, false), None);
        assert_eq!(p.phase(false), Phase::Used);
        assert!(p.can_answer("222 222").unwrap_err().contains("stopped waiting"));
    }

    #[test]
    fn allowed_but_gone_first_says_so() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let _rx = ask(&mut p, 1, "111 111");
        p.answer("111 111", true).unwrap();
        assert_eq!(p.done(1, false), Some(LEFT));
        assert_eq!(p.phase(false), Phase::Used);
        // Allowed, then the Welcome couldn't go out.
        p.new_code().unwrap();
        let _rx = ask(&mut p, 2, "222 222");
        p.answer("222 222", true).unwrap();
        assert_eq!(p.done(2, true), None);
        p.failed();
        assert_eq!(p.phase(false), Phase::Used);
    }

    #[test]
    fn an_answer_is_for_the_digits_shown() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let first = ask(&mut p, 1, "111 111");
        // No second code while one asks.
        assert!(p.new_code().is_err());
        assert!(p.answer("999 999", true).is_err());
        // Another phone replaced the prompt: the first is turned away, and
        // an answer meant for it doesn't admit the second.
        let _second = ask(&mut p, 2, "222 222");
        assert!(!first.recv().unwrap());
        assert!(p.answer("111 111", true).unwrap_err().contains("Another phone"));
        assert!(matches!(p.phase(false), Phase::Asking { code, .. } if code == "222 222"));
        // The first's connection ending changes nothing for the second.
        assert_eq!(p.done(1, false), None);
        assert!(matches!(p.phase(false), Phase::Asking { .. }));
    }

    #[test]
    fn a_stopped_path_turns_its_phone_away() {
        let mut p = Pairing::default();
        p.new_code().unwrap();
        let (tx, rx) = mpsc::channel();
        p.code_used();
        p.request(1, Via::Lan, "Pixel".into(), "111 111".into(), tx);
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
        let rx = ask(&mut p, 1, "111 111");
        p.off();
        assert!(!rx.recv().unwrap());
        assert_eq!(p.phase(false), Phase::None);
    }
}
