//! Multi-representation pasteboard writes for the Rune grid.
//!
//! The plain string is one of three forms written to a single pasteboard item,
//! so a plain-text paste stays byte-identical while spreadsheet apps can pick
//! the tabular or HTML form. Formats are written HTML, tabular text, plain
//! string last, then the item is committed in one `clearContents`/`writeObjects`
//! pair. The OS work is done on a worker thread; callers only wait for its
//! bounded result.
//!
//! Keeping the write behind [`PasteboardSink`] lets the orchestration and its
//! failure path be tested without touching the real pasteboard.

use std::sync::mpsc;
use std::time::Duration;

/// The three representations of one bounded grid copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteboardForms {
    /// Byte-identical to the existing grid CSV copy.
    pub string: String,
    /// Tab-delimited spreadsheet form.
    pub tabular_text: String,
    /// HTML `<table>` form.
    pub html: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteboardType {
    Html,
    TabularText,
    String,
}

/// One pasteboard type on one item. Implementations own their item and commit.
trait PasteboardSink {
    fn set(&self, kind: PasteboardType, value: &str) -> Result<(), String>;
    fn commit(&self) -> Result<(), String>;
}

/// Write every form in compatibility order, then commit.
fn write_all<S: PasteboardSink>(forms: &PasteboardForms, sink: &S) -> Result<(), String> {
    let ordered = [
        (PasteboardType::Html, forms.html.as_str()),
        (PasteboardType::TabularText, forms.tabular_text.as_str()),
        (PasteboardType::String, forms.string.as_str()),
    ];
    for (kind, value) in ordered {
        sink.set(kind, value)?;
    }
    sink.commit()
}

/// Write all three representations to the system pasteboard in one item.
///
/// Returns `Err` on any OS refusal or worker failure so callers can fall back
/// to the original single-type `Tx::copy` write.
pub fn write_system_pasteboard(forms: &PasteboardForms) -> Result<(), String> {
    let forms = forms.clone();
    let (reply_tx, reply_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("mydbms-pasteboard".into())
        .spawn(move || {
            let result = write_to_system(&forms);
            let _ = reply_tx.send(result);
        })
        .map_err(|e| format!("pasteboard worker: {e}"))?;
    reply_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|e| format!("pasteboard worker: {e}"))?
}

#[cfg(target_os = "macos")]
fn write_to_system(forms: &PasteboardForms) -> Result<(), String> {
    use objc2::rc::autoreleasepool;

    autoreleasepool(|_| unsafe {
        let board = objc2_app_kit::NSPasteboard::generalPasteboard();
        let item = objc2_app_kit::NSPasteboardItem::new();
        write_all(forms, &SystemSink { board, item })
    })
}

#[cfg(not(target_os = "macos"))]
fn write_to_system(_forms: &PasteboardForms) -> Result<(), String> {
    Err("multi-representation pasteboard is macOS only".into())
}

#[cfg(target_os = "macos")]
struct SystemSink {
    board: objc2::rc::Retained<objc2_app_kit::NSPasteboard>,
    item: objc2::rc::Retained<objc2_app_kit::NSPasteboardItem>,
}

#[cfg(target_os = "macos")]
impl PasteboardSink for SystemSink {
    fn set(&self, kind: PasteboardType, value: &str) -> Result<(), String> {
        use objc2_foundation::NSString;

        let accepted = unsafe {
            let pasteboard_type = match kind {
                PasteboardType::Html => objc2_app_kit::NSPasteboardTypeHTML,
                PasteboardType::TabularText => objc2_app_kit::NSPasteboardTypeTabularText,
                PasteboardType::String => objc2_app_kit::NSPasteboardTypeString,
            };
            self.item
                .setString_forType(&NSString::from_str(value), pasteboard_type)
        };
        if accepted {
            Ok(())
        } else {
            Err(format!("the pasteboard refused the {kind:?} form"))
        }
    }

    fn commit(&self) -> Result<(), String> {
        use objc2::runtime::ProtocolObject;
        use objc2_foundation::NSArray;

        unsafe {
            self.board.clearContents();
            let items = NSArray::from_vec(vec![ProtocolObject::from_retained(self.item.clone())]);
            if self.board.writeObjects(&items) {
                Ok(())
            } else {
                Err("the pasteboard refused the content".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Recorder {
        calls: RefCell<Vec<(String, String)>>,
        committed: RefCell<bool>,
    }

    impl Recorder {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                committed: RefCell::new(false),
            }
        }
    }

    impl PasteboardSink for Recorder {
        fn set(&self, kind: PasteboardType, value: &str) -> Result<(), String> {
            let label = match kind {
                PasteboardType::Html => "html",
                PasteboardType::TabularText => "tabular_text",
                PasteboardType::String => "string",
            };
            self.calls
                .borrow_mut()
                .push((label.into(), value.to_owned()));
            Ok(())
        }
        fn commit(&self) -> Result<(), String> {
            *self.committed.borrow_mut() = true;
            Ok(())
        }
    }

    fn forms() -> PasteboardForms {
        PasteboardForms {
            string: "id,name\r\n7,Ada\r\n".into(),
            tabular_text: "id\tname\r\n7\tAda\r\n".into(),
            html: "<table><tr><th>id</th></tr></table>".into(),
        }
    }

    #[test]
    fn write_all_sets_every_type_and_commits() {
        let recorder = Recorder::new();
        write_all(&forms(), &recorder).expect("all forms written");
        assert_eq!(
            *recorder.calls.borrow(),
            vec![
                ("html".into(), "<table><tr><th>id</th></tr></table>".into()),
                ("tabular_text".into(), "id\tname\r\n7\tAda\r\n".into()),
                ("string".into(), "id,name\r\n7,Ada\r\n".into()),
            ]
        );
        assert!(*recorder.committed.borrow());
    }

    #[test]
    fn write_all_stops_before_commit_when_a_type_is_refused() {
        struct RefusingSink;
        impl PasteboardSink for RefusingSink {
            fn set(&self, kind: PasteboardType, _value: &str) -> Result<(), String> {
                Err(format!("refused {kind:?}"))
            }
            fn commit(&self) -> Result<(), String> {
                panic!("commit must not run after a refused form")
            }
        }
        assert!(write_all(&forms(), &RefusingSink).is_err());
    }

    #[test]
    fn forms_keep_the_existing_plain_text_bytes_unchanged() {
        assert_eq!(
            forms().string,
            "id,name\r\n7,Ada\r\n",
            "the plain string must stay byte-identical to the CSV copy"
        );
    }
}
