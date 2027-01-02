//! Unicode normalization. See `wit-properties/world.wit`.

use alloc::string::String;

use icu::normalizer::{
    ComposingNormalizer, ComposingNormalizerBorrowed, DecomposingNormalizer,
    DecomposingNormalizerBorrowed,
};

use crate::properties::Component;
use crate::properties::exports::wado::icu::normalizer::Guest;

fn composed(by: ComposingNormalizerBorrowed<'static>, text: &str) -> String {
    by.normalize(text).into_owned()
}

fn decomposed(by: DecomposingNormalizerBorrowed<'static>, text: &str) -> String {
    by.normalize(text).into_owned()
}

impl Guest for Component {
    fn nfc(text: String) -> String {
        composed(ComposingNormalizer::new_nfc(), &text)
    }

    fn nfd(text: String) -> String {
        decomposed(DecomposingNormalizer::new_nfd(), &text)
    }

    fn nfkc(text: String) -> String {
        composed(ComposingNormalizer::new_nfkc(), &text)
    }

    fn nfkd(text: String) -> String {
        decomposed(DecomposingNormalizer::new_nfkd(), &text)
    }

    fn is_nfc(text: String) -> bool {
        ComposingNormalizer::new_nfc().is_normalized(&text)
    }
}
