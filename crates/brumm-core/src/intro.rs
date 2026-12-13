//! Contact cards and introductions (SPEC.md §5.2), pure logic without I/O.
//!
//! Alice shares Bob with Carol as a [`ContactCard`]: Bob's signed profile as Alice knows it plus an
//! [`Intro`] signed by Alice ("Alice introduces Carol to Bob"). Carol sends Bob a
//! [`ContactRequest`] (her profile and the intro) on a session from Bob's fallback key. Bob shows
//! it for Accept / Decline only if the intro checks out and Alice is his contact; anything else
//! is dropped without a trace.

use ed25519_dalek::Signature;
use serde::{Deserialize, Serialize};

use crate::identity::{Profile, UserIdentity, UserKey, verify_signature};

const INTRO_DOMAIN: &[u8] = b"brumm 2026 introduction v1";
/// How long an introduction can be used to send a request.
pub const INTRO_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// "`introducer` introduces `introducee` to `subject`", signed by the introducer's user key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intro {
    pub introducer: UserKey,
    pub introducee: UserKey,
    pub subject: UserKey,
    pub at_ms: u64,
    pub signature: Signature,
}

impl Intro {
    pub fn sign(
        introducer: &UserIdentity,
        introducee: UserKey,
        subject: UserKey,
        at_ms: u64,
    ) -> Self {
        let mut intro = Self {
            introducer: introducer.public(),
            introducee,
            subject,
            at_ms,
            signature: Signature::from_bytes(&[0; Signature::BYTE_SIZE]),
        };
        intro.signature = introducer.sign(&intro.signed_bytes());
        intro
    }

    fn signed_bytes(&self) -> Vec<u8> {
        [
            INTRO_DOMAIN,
            &self.introducer,
            &self.introducee,
            &self.subject,
            &self.at_ms.to_le_bytes(),
        ]
        .concat()
    }

    pub fn verify(&self) -> bool {
        verify_signature(&self.introducer, &self.signed_bytes(), &self.signature)
    }

    /// Still usable at `now_ms` (a clock running a little ahead is tolerated).
    pub fn is_fresh(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.at_ms) <= INTRO_TTL_MS
    }
}

/// A contact shared in a chat: who it is (signed by that person) and the sender's introduction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCard {
    pub profile: Profile,
    pub intro: Intro,
}

impl ContactCard {
    /// Whether `me` may send a request with this card, received from `sender`.
    pub fn is_valid_from(&self, sender: &UserKey, me: &UserKey, now_ms: u64) -> bool {
        let subject = self.profile.user_key();
        self.profile.devices.verify()
            && self.intro.verify()
            && self.intro.is_fresh(now_ms)
            && self.intro.introducer == *sender
            && self.intro.introducee == *me
            && self.intro.subject == subject
            && subject != *me
            && subject != *sender
    }
}

/// Plaintext of `Frame::Introduce`: the requester's profile and the introduction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactRequest {
    pub profile: Profile,
    pub intro: Intro,
}

impl ContactRequest {
    /// Whether `me` should show this request: `introducer_known` tells whether the introducer is
    /// one of our contacts. The profile's signature and device are checked by the caller.
    pub fn is_acceptable(&self, me: &UserKey, introducer_known: bool, now_ms: u64) -> bool {
        self.intro.verify()
            && self.intro.is_fresh(now_ms)
            && self.intro.subject == *me
            && self.intro.introducee == self.profile.user_key()
            && self.intro.introducer != *me
            && introducer_known
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::tests::TestUser;

    const NOW: u64 = 1_000_000;

    struct Cast {
        alice: TestUser,
        bob: TestUser,
        carol: TestUser,
    }

    fn cast() -> Cast {
        Cast {
            alice: TestUser::new("Alice"),
            bob: TestUser::new("Bob"),
            carol: TestUser::new("Carol"),
        }
    }

    /// Alice shares Bob with Carol.
    fn card(cast: &Cast) -> ContactCard {
        ContactCard {
            profile: cast.bob.profile.clone(),
            intro: Intro::sign(&cast.alice.identity, cast.carol.key(), cast.bob.key(), NOW),
        }
    }

    #[test]
    fn a_card_is_valid_only_for_its_introducee_from_its_introducer() {
        let cast = cast();
        let card = card(&cast);
        assert!(card.is_valid_from(&cast.alice.key(), &cast.carol.key(), NOW));
        assert!(!card.is_valid_from(&cast.bob.key(), &cast.carol.key(), NOW));
        assert!(!card.is_valid_from(&cast.alice.key(), &cast.bob.key(), NOW));
        assert!(!card.is_valid_from(&cast.alice.key(), &cast.carol.key(), NOW + INTRO_TTL_MS + 1));
    }

    #[test]
    fn a_forged_or_swapped_card_is_refused() {
        let cast = cast();
        let mut forged = card(&cast);
        forged.intro.at_ms += 1;
        assert!(!forged.is_valid_from(&cast.alice.key(), &cast.carol.key(), NOW));
        let mut swapped = card(&cast);
        swapped.profile = cast.alice.profile.clone();
        assert!(!swapped.is_valid_from(&cast.alice.key(), &cast.carol.key(), NOW));
    }

    #[test]
    fn a_request_needs_a_known_introducer_and_matching_parties() {
        let cast = cast();
        let request = ContactRequest {
            profile: cast.carol.profile.clone(),
            intro: card(&cast).intro,
        };
        assert!(request.is_acceptable(&cast.bob.key(), true, NOW));
        assert!(!request.is_acceptable(&cast.bob.key(), false, NOW));
        assert!(!request.is_acceptable(&cast.alice.key(), true, NOW));
        let impostor = ContactRequest {
            profile: cast.alice.profile.clone(),
            intro: request.intro.clone(),
        };
        assert!(!impostor.is_acceptable(&cast.bob.key(), true, NOW));
    }
}
