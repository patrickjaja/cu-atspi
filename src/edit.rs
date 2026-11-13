//! `set_text`: `SetTextContents`, else delete + insert with rollback.

use crate::bus::CallError;

/// The EditableText/Text calls `set_text` needs (mockable).
#[allow(async_fn_in_trait)]
pub(crate) trait EditOps {
    async fn set_contents(&self, text: &str) -> Result<bool, CallError>;
    async fn char_count(&self) -> Result<i32, CallError>;
    async fn get_text(&self, start: i32, end: i32) -> Result<String, CallError>;
    async fn delete(&self, start: i32, end: i32) -> Result<bool, CallError>;
    /// `InsertText(position, text, length)`; length is in bytes (at-spi2-core
    /// passes it to `g_utf8`-unaware toolkits as a byte count).
    async fn insert(&self, position: i32, text: &str, length: i32) -> Result<bool, CallError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SetTextOutcome {
    pub ok: Option<bool>,
    pub method: &'static str,
    pub error: Option<String>,
}

pub(crate) fn byte_len(text: &str) -> i32 {
    i32::try_from(text.len()).unwrap_or(i32::MAX)
}

/// `may_read_old` is false for secrets: their old text is never read, so it
/// cannot be put back if the insert fails.
pub(crate) async fn set_text_with<E: EditOps>(
    e: &E,
    text: &str,
    may_read_old: bool,
) -> Result<SetTextOutcome, CallError> {
    match e.set_contents(text).await {
        Ok(true) => {
            return Ok(SetTextOutcome {
                ok: Some(true),
                method: "set_text_contents",
                error: None,
            });
        }
        Err(CallError::Timeout(_)) => {
            return Ok(SetTextOutcome {
                ok: None,
                method: "dispatched",
                error: None,
            });
        }
        Err(CallError::Gone(m)) => return Err(CallError::Gone(m)),
        Ok(false) | Err(CallError::Reply(_) | CallError::Other(_)) => {}
    }
    let fail = |error: String| SetTextOutcome {
        ok: Some(false),
        method: "delete_insert",
        error: Some(error),
    };
    let count = e.char_count().await.unwrap_or(-1);
    let old = if may_read_old && count > 0 {
        e.get_text(0, count).await.ok()
    } else {
        None
    };
    if count > 0 && !matches!(e.delete(0, count).await, Ok(true)) {
        return Ok(fail("DeleteText failed; the field is unchanged".into()));
    }
    if matches!(e.insert(0, text, byte_len(text)).await, Ok(true)) {
        return Ok(SetTextOutcome {
            ok: Some(true),
            method: "delete_insert",
            error: None,
        });
    }
    let error = match old {
        Some(old) if !old.is_empty() => {
            if matches!(e.insert(0, &old, byte_len(&old)).await, Ok(true)) {
                "InsertText failed; the previous text was put back"
            } else {
                "InsertText failed and the previous text could not be put back; the field is empty"
            }
        }
        Some(_) => "InsertText failed; the field is empty",
        None if count > 0 => {
            "InsertText failed; the previous text was not read (secret field) and the field is empty"
        }
        None => "InsertText failed",
    };
    Ok(fail(error.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Field {
        text: RefCell<String>,
        set_ok: bool,
        insert_fails: RefCell<usize>,
        log: RefCell<Vec<String>>,
    }

    impl Field {
        fn new(text: &str, set_ok: bool, insert_fails: usize) -> Self {
            Field {
                text: RefCell::new(text.into()),
                set_ok,
                insert_fails: RefCell::new(insert_fails),
                log: RefCell::new(Vec::new()),
            }
        }
    }

    impl EditOps for Field {
        async fn set_contents(&self, text: &str) -> Result<bool, CallError> {
            if self.set_ok {
                *self.text.borrow_mut() = text.into();
            }
            Ok(self.set_ok)
        }
        async fn char_count(&self) -> Result<i32, CallError> {
            Ok(self.text.borrow().chars().count() as i32)
        }
        async fn get_text(&self, _: i32, _: i32) -> Result<String, CallError> {
            self.log.borrow_mut().push("get".into());
            Ok(self.text.borrow().clone())
        }
        async fn delete(&self, _: i32, _: i32) -> Result<bool, CallError> {
            self.text.borrow_mut().clear();
            Ok(true)
        }
        async fn insert(&self, _: i32, text: &str, length: i32) -> Result<bool, CallError> {
            self.log.borrow_mut().push(format!("insert {length}"));
            let mut fails = self.insert_fails.borrow_mut();
            if *fails > 0 {
                *fails -= 1;
                return Ok(false);
            }
            *self.text.borrow_mut() = text.into();
            Ok(true)
        }
    }

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn set_contents_first() {
        let f = Field::new("old", true, 0);
        let o = run(set_text_with(&f, "new", true)).unwrap();
        assert_eq!((o.ok, o.method), (Some(true), "set_text_contents"));
        assert_eq!(*f.text.borrow(), "new");
    }

    #[test]
    fn fallback_uses_byte_length() {
        let f = Field::new("old", false, 0);
        let o = run(set_text_with(&f, "h\u{e9}llo", true)).unwrap();
        assert_eq!((o.ok, o.method), (Some(true), "delete_insert"));
        assert_eq!(*f.text.borrow(), "h\u{e9}llo");
        assert!(f.log.borrow().contains(&"insert 6".to_string()));
    }

    #[test]
    fn failed_insert_puts_old_text_back() {
        let f = Field::new("keep me", false, 1);
        let o = run(set_text_with(&f, "new", true)).unwrap();
        assert_eq!(o.ok, Some(false));
        assert!(o.error.unwrap().contains("put back"));
        assert_eq!(*f.text.borrow(), "keep me");
    }

    #[test]
    fn secret_old_text_is_never_read() {
        let f = Field::new("hunter2", false, 1);
        let o = run(set_text_with(&f, "new", false)).unwrap();
        assert_eq!(o.ok, Some(false));
        assert!(o.error.unwrap().contains("secret"));
        assert!(!f.log.borrow().contains(&"get".to_string()));
    }

    #[test]
    fn rollback_failure_is_reported() {
        let f = Field::new("old", false, 2);
        let o = run(set_text_with(&f, "new", true)).unwrap();
        assert!(o.error.unwrap().contains("could not be put back"));
    }
}
