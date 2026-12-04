pub(super) const SUBJECT_LIMIT: usize = 72;

#[derive(Default, PartialEq, Eq)]
pub(super) struct Conventional {
    pub(super) kind: String,
    pub(super) scope: String,
    pub(super) breaking: bool,
    pub(super) description: String,
    pub(super) body: String,
    pub(super) footer: String,
}

impl Conventional {
    pub(super) fn parse(text: &str) -> Self {
        let text = text.replace("\r\n", "\n");
        let text = text.trim_start_matches('\n');
        let (subject, rest) = text.split_once('\n').unwrap_or((text, ""));
        let subject = subject.trim();
        let mut form = Self {
            description: subject.to_owned(),
            ..Default::default()
        };
        if let Some((prefix, description)) = subject.split_once(": ") {
            let breaking = prefix.ends_with('!');
            let prefix = prefix.strip_suffix('!').unwrap_or(prefix);
            let parts = if let Some((kind, scope)) = prefix.split_once('(') {
                scope.strip_suffix(')').map(|scope| (kind, scope))
            } else {
                Some((prefix, ""))
            };
            if let Some((kind, scope)) = parts
                && token(kind)
                && !scope.contains(['(', ')'])
            {
                form.kind = kind.to_owned();
                form.scope = scope.to_owned();
                form.breaking = breaking;
                form.description = description.to_owned();
            }
        }

        let rest = rest.trim_matches(['\r', '\n']);
        let (body, footer) = if let Some((body, footer)) = rest.rsplit_once("\n\n")
            && is_footer(footer)
        {
            (body, footer)
        } else if !rest.contains("\n\n") && is_footer(rest) {
            ("", rest)
        } else {
            (rest, "")
        };
        form.body = body.to_owned();
        form.footer = footer.to_owned();
        form
    }

    pub(super) fn subject(&self) -> String {
        let description = self.description.trim();
        if self.kind.is_empty() {
            return description.to_owned();
        }
        let mut subject = self.kind.clone();
        let scope = self.scope.trim();
        if !scope.is_empty() {
            subject.push('(');
            subject.push_str(scope);
            subject.push(')');
        }
        if self.breaking {
            subject.push('!');
        }
        subject.push_str(": ");
        subject.push_str(description);
        subject
    }

    pub(super) fn message(&self) -> String {
        let mut message = self.subject();
        for section in [&self.body, &self.footer] {
            if !section.trim().is_empty() {
                message.push_str("\n\n");
                message.push_str(section.trim_matches(['\r', '\n']));
            }
        }
        message
    }
}

fn token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_footer(section: &str) -> bool {
    let line = section.lines().next().unwrap_or_default();
    if let Some((key, value)) = line.split_once(": ") {
        return (token(key) || key == "BREAKING CHANGE") && !value.trim().is_empty();
    }
    line.split_once(" #")
        .is_some_and(|(key, value)| token(key) && !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_scope_breaking_change_body_and_multiple_footers() {
        let text = "feat(ui/forms)!: 扩展模板\n\nKeep the draft.\n\n    Example code\n\nBREAKING CHANGE: a new format\n  with details\nCloses #42\nSigned-off-by: A <a@example.net>";
        let form = Conventional::parse(text);
        assert_eq!(form.kind, "feat");
        assert_eq!(form.scope, "ui/forms");
        assert!(form.breaking);
        assert_eq!(form.description, "扩展模板");
        assert_eq!(form.body, "Keep the draft.\n\n    Example code");
        assert!(form.footer.starts_with("BREAKING CHANGE:"));
        assert_eq!(form.message(), text);
    }

    #[test]
    fn preserves_plain_titles_custom_types_and_footer_only_messages() {
        for text in [
            "Initial commit",
            "Merge branch 'main'",
            "Revert \"fix: wording\"",
            "A plain title\n\n# Keep this heading\n\nBody",
        ] {
            let form = Conventional::parse(text);
            assert!(form.kind.is_empty());
            assert_eq!(form.message(), text);
        }
        let text = "Project-Type: subject\n\nCloses #1";
        let form = Conventional::parse(text);
        assert_eq!(form.kind, "Project-Type");
        assert_eq!(form.footer, "Closes #1");
        assert!(form.body.is_empty());
        assert_eq!(form.message(), text);
    }
}
