//! The two languages of the interface, side by side where they are used. What goes over the wire or into the log stays
//! English.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Globalization::GetUserDefaultUILanguage;

static RUSSIAN: AtomicBool = AtomicBool::new(false);

/// `ru`, `en`, or anything else for the language of Windows.
pub fn set(choice: &str) {
    const LANG_RUSSIAN: u16 = 0x19;
    let russian = match choice {
        "ru" => true,
        "en" => false,
        _ => (unsafe { GetUserDefaultUILanguage() } & 0x3FF) == LANG_RUSSIAN,
    };
    RUSSIAN.store(russian, Ordering::Relaxed);
}

pub fn t(en: &'static str, ru: &'static str) -> &'static str {
    if RUSSIAN.load(Ordering::Relaxed) {
        ru
    } else {
        en
    }
}

/// [`t`] for texts with values in them: `tf!("Paired with {name}.", "{name} подключён.")`.
macro_rules! tf {
    ($en:literal, $ru:literal) => {
        if $crate::lang::t("", "ru").is_empty() { format!($en) } else { format!($ru) }
    };
}
pub(crate) use tf;
