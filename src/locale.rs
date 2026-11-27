//! 岛仔的界面语言，在窗口和托盘线程间共享。

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Chinese,
    English,
}

impl Language {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Chinese => "zh-CN",
            Self::English => "en",
        }
    }

    pub(crate) fn parse(value: &str) -> Self {
        match value {
            "en" => Self::English,
            _ => Self::Chinese,
        }
    }
}

#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(test))]
static ENGLISH: AtomicBool = AtomicBool::new(false);

// 界面测试可并行运行，语言切换只影响当前测试。
#[cfg(test)]
thread_local! {
    static ENGLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set(language: Language) {
    let english = language == Language::English;
    #[cfg(not(test))]
    ENGLISH.store(english, Ordering::Relaxed);
    #[cfg(test)]
    ENGLISH.set(english);
}

pub fn is_english() -> bool {
    #[cfg(not(test))]
    return ENGLISH.load(Ordering::Relaxed);
    #[cfg(test)]
    ENGLISH.get()
}

#[macro_export]
macro_rules! tr {
    ($chinese:literal, $english:literal $(,)?) => {
        if $crate::locale::is_english() { $english } else { $chinese }
    };
    ($chinese:literal, $english:literal; $($args:tt)*) => {
        if $crate::locale::is_english() {
            format!($english, $($args)*)
        } else {
            format!($chinese, $($args)*)
        }
    };
}
