//! Rarity is two questions, as LLVM and GCC ask them: whether the branch to a
//! path is rarely taken, and whether the path rarely runs in the whole
//! program. A marker states one answer or both, and each pass reads the half it
//! needs. See
//! [WEP: Profile-Guided Optimization](../../docs/wep-2026-10-25-profile-guided-optimization.md).

use crate::intrinsic::Intrinsic;

/// The half of rarity a pass reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rarity {
    /// The path runs rarely in the whole program: what pricing, inlining and
    /// outlining read.
    Cold,
    /// The branch to the path is rarely taken: what a branch hint reads.
    Unlikely,
}

/// What a marker states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mark {
    /// Unlikely and cold: `cold_path`.
    ColdPath,
    /// Unlikely, not cold: `unlikely_path`.
    Unlikely,
    /// Cold, not unlikely: `cold_code`.
    Cold,
}

impl Mark {
    pub const ALL: [Self; 3] = [Self::ColdPath, Self::Unlikely, Self::Cold];

    /// The mark stating these answers, where either is yes.
    #[must_use]
    pub fn of(unlikely: bool, cold: bool) -> Option<Self> {
        match (unlikely, cold) {
            (true, true) => Some(Self::ColdPath),
            (true, false) => Some(Self::Unlikely),
            (false, true) => Some(Self::Cold),
            (false, false) => None,
        }
    }

    /// The mark `intrinsic` states, where it is a marker.
    #[must_use]
    pub fn of_intrinsic(intrinsic: Intrinsic) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|mark| mark.intrinsic() == intrinsic)
    }

    /// The intrinsic stating this mark. A program writes `cold_path`, and a
    /// profile any of the three.
    #[must_use]
    pub fn intrinsic(self) -> Intrinsic {
        match self {
            Self::ColdPath => Intrinsic::ColdPath,
            Self::Unlikely => Intrinsic::UnlikelyPath,
            Self::Cold => Intrinsic::ColdCode,
        }
    }

    #[must_use]
    pub fn states(self, rarity: Rarity) -> bool {
        match (self, rarity) {
            (Self::ColdPath, _)
            | (Self::Unlikely, Rarity::Unlikely)
            | (Self::Cold, Rarity::Cold) => true,
            (Self::Unlikely, Rarity::Cold) | (Self::Cold, Rarity::Unlikely) => false,
        }
    }

    /// The answers, as a marked region's listing spells them.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::ColdPath => "unlikely cold",
            Self::Unlikely => "unlikely",
            Self::Cold => "cold",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_states_exactly_the_answers_it_is_made_of() {
        for unlikely in [false, true] {
            for cold in [false, true] {
                let states = |rarity| Mark::of(unlikely, cold).is_some_and(|m| m.states(rarity));
                assert_eq!(states(Rarity::Unlikely), unlikely);
                assert_eq!(states(Rarity::Cold), cold);
            }
        }
    }
}
