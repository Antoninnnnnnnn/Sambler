use super::{CONSENT_FILE, CONSENT_VERSION, ConsentRecord, Store, StoreError, write_atomic};
use crate::{
    ipc::{PersonalRules, PersonalRulesInput},
    settings::{HISTORY_DAYS_CHOICES, HistoryOptions},
    text::{Expression, LexiconEntry, RuleConflict, validate_rules},
};
use serde::{Deserialize, Serialize};
use std::{fs, io};
use zeroize::Zeroizing;

pub(super) const RULES_FILE: &str = "personal-rules.bin";
pub(super) const HISTORY_POLICY: &str = "history-policy.bin";

#[derive(Serialize, Deserialize)]
struct RulesRecord {
    version: u32,
    lexicon: Vec<LexiconEntry>,
    expressions: Vec<Expression>,
}

#[derive(Serialize, Deserialize)]
struct HistoryRecord {
    version: u32,
    options: HistoryOptions,
}

impl Store {
    /// A profile whose privacy choices are unreadable opens with ordinary
    /// preferences only. Do not decrypt the other files in that profile.
    pub(crate) fn withheld_personal_rules(&self) -> PersonalRules {
        PersonalRules {
            lexicon: Vec::new(),
            expressions: Vec::new(),
            unreadable: self
                .root()
                .dir
                .join(RULES_FILE)
                .try_exists()
                .unwrap_or(true),
        }
    }

    pub(crate) fn load_personal_rules(&self) -> PersonalRules {
        match self.read_protected::<RulesRecord>(RULES_FILE) {
            // Rules that break a newer validation (conflict, new limit) are still
            // the user's own: show them so they can be corrected. "Unreadable"
            // means another account's file.
            Ok(Some(record)) if record.version == 1 => PersonalRules {
                lexicon: record.lexicon,
                expressions: record.expressions,
                unreadable: false,
            },
            other => PersonalRules {
                lexicon: Vec::new(),
                expressions: Vec::new(),
                unreadable: !matches!(other, Ok(None)),
            },
        }
    }

    /// Nonempty conflicts mean nothing was changed on disk or in memory.
    pub(crate) fn save_personal_rules(
        &self,
        input: &PersonalRulesInput,
    ) -> Result<Vec<RuleConflict>, StoreError> {
        let conflicts = validate_rules(&input.lexicon, &input.expressions);
        if conflicts.is_empty() && !self.root().ephemeral {
            self.write_protected(
                RULES_FILE,
                &RulesRecord {
                    version: 1,
                    lexicon: input.lexicon.clone(),
                    expressions: input.expressions.clone(),
                },
            )?;
        }
        Ok(conflicts)
    }

    pub(crate) fn load_history_options(&self) -> Result<Option<HistoryOptions>, StoreError> {
        self.read_protected::<HistoryRecord>(HISTORY_POLICY)?
            .map(|record| {
                if record.version == 1
                    && HISTORY_DAYS_CHOICES.contains(&record.options.retention_days)
                {
                    Ok(record.options)
                } else {
                    Err(StoreError::Protect)
                }
            })
            .transpose()
    }

    pub(crate) fn save_history_options(&self, options: &HistoryOptions) -> Result<(), StoreError> {
        self.write_protected(
            HISTORY_POLICY,
            &HistoryRecord {
                version: 1,
                options: options.clone(),
            },
        )
    }

    /// Check the privacy choices before opening, purging or migrating the DB.
    pub(crate) fn protected_profile_unreadable(&self) -> bool {
        self.load_history_options().is_err()
            || !matches!(
                self.read_protected::<ConsentRecord>(CONSENT_FILE),
                Ok(None)
                    | Ok(Some(ConsentRecord {
                        version: 1..=CONSENT_VERSION,
                        ..
                    }))
            )
    }

    fn read_protected<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
    ) -> Result<Option<T>, StoreError> {
        let bytes = match fs::read(self.root().dir.join(name)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StoreError::Io),
        };
        let plain = self
            .protector
            .unprotect(&bytes)
            .map_err(|_| StoreError::Protect)?;
        serde_json::from_slice(&plain)
            .map(Some)
            .map_err(|_| StoreError::Protect)
    }

    fn write_protected(&self, name: &str, record: &impl Serialize) -> Result<(), StoreError> {
        if self.root().ephemeral {
            return Err(StoreError::Ephemeral);
        }
        let plain = Zeroizing::new(serde_json::to_vec(record).map_err(|_| StoreError::Io)?);
        let sealed = self
            .protector
            .protect(&plain)
            .map_err(|_| StoreError::Protect)?;
        write_atomic(&self.root().dir.join(name), &sealed).map_err(|_| StoreError::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{ProtectError, Protector};
    use crate::storage::{DataRoot, Edition};
    use crate::text::LexiconEntry;
    use std::sync::Arc;
    use zeroize::Zeroizing;

    struct Plain;
    impl Protector for Plain {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
            Ok(plain.to_vec())
        }
        fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
            Ok(Zeroizing::new(blob.to_vec()))
        }
    }

    #[test]
    fn rules_that_no_longer_validate_are_shown_to_be_corrected() {
        let dir = std::env::temp_dir().join(format!("sambler-rules-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(
            DataRoot {
                edition: Edition::Portable,
                webview_dir: dir.join("WebView2"),
                dir: dir.clone(),
                ephemeral: false,
            },
            Arc::new(Plain),
        );
        let entry = |id: &str, written: &str| LexiconEntry {
            id: id.into(),
            heard: "melusine".into(),
            written: written.into(),
            enabled: true,
            apply_in_faithful: true,
        };
        let lexicon = vec![entry("one", "Mélusine"), entry("two", "Mélusyne")];
        assert!(!validate_rules(&lexicon, &[]).is_empty());
        store
            .write_protected(
                RULES_FILE,
                &RulesRecord {
                    version: 1,
                    lexicon: lexicon.clone(),
                    expressions: vec![],
                },
            )
            .unwrap();
        let loaded = store.load_personal_rules();
        // A record of an unknown version is still left alone.
        store
            .write_protected(
                RULES_FILE,
                &RulesRecord {
                    version: 2,
                    lexicon: lexicon.clone(),
                    expressions: vec![],
                },
            )
            .unwrap();
        let newer = store.load_personal_rules();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!loaded.unreadable);
        assert_eq!(loaded.lexicon, lexicon);
        assert!(newer.unreadable && newer.lexicon.is_empty());
    }
}
