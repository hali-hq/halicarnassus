//! Helpers on [`MessageSender`] (`host.item-sender`, `host.outgoing-sender`).

use crate::MessageSender;

impl MessageSender {
    /// Whether the user sent it themselves, just not at this Mac: typed on
    /// their paired phone in the mobile app (`mobile:<device id>`). Show it
    /// as theirs, labelled with where it came from, not as someone else's.
    pub fn is_user(&self) -> bool {
        self.reference.starts_with("mobile:")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_phone_is_the_user() {
        let sender =
            |reference: &str| MessageSender { reference: reference.into(), name: "x".into() };
        assert!(sender("mobile:d1").is_user());
        for other in ["thread:t1", "plugin:tasks", "session:outside", "mobilex", ""] {
            assert!(!sender(other).is_user(), "{other}");
        }
    }
}
