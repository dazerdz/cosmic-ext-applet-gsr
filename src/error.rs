// SPDX-License-Identifier: GPL-3.0-only

//! Typed user-facing errors mapped to localized Fluent strings.

use crate::fl;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppletError {
    GsrMissing,
    GsrUiNotRunning,
    GsrStartTimeout,
    CommandFailed(String),
    FolderFailed(String),
}

impl AppletError {
    #[must_use]
    pub fn to_localized_string(&self) -> String {
        match self {
            Self::GsrMissing => fl!("gsr-missing"),
            Self::GsrUiNotRunning => fl!("gsr-ui-not-running"),
            Self::GsrStartTimeout => fl!("err-start-timeout"),
            Self::CommandFailed(detail) if detail.is_empty() => fl!("err-command-failed"),
            Self::CommandFailed(detail) => format!("{}: {detail}", fl!("err-command-failed")),
            Self::FolderFailed(detail) if detail.is_empty() => fl!("err-folder-failed"),
            Self::FolderFailed(detail) => format!("{}: {detail}", fl!("err-folder-failed")),
        }
    }
}

impl std::fmt::Display for AppletError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_localized_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_errors_are_non_empty() {
        let variants = [
            AppletError::GsrMissing,
            AppletError::GsrUiNotRunning,
            AppletError::GsrStartTimeout,
            AppletError::CommandFailed("exit code 1".into()),
            AppletError::FolderFailed("missing".into()),
        ];
        for err in variants {
            assert!(!err.to_localized_string().trim().is_empty());
        }
    }
}
