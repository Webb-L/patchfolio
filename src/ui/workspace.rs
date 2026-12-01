#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    Files,
    Changes,
    History,
}

impl Entry {
    pub fn key(self) -> &'static str {
        match self {
            Self::Files => "files_page",
            Self::Changes => "changes",
            Self::History => "history",
        }
    }
}
