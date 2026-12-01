rust_i18n::i18n!("locales", fallback = "en");

mod document_command;
mod files;
pub mod git;
mod process;
pub mod storage;
mod ui;

pub use ui::run;
