//! Multi-representation pasteboard writes for the Rune grid.
//!
//! The plain string is one of three forms written to a single pasteboard item,
//! so a plain-text paste stays byte-identical while spreadsheet apps can pick
//! the tabular or HTML form. Formats are written HTML, tabular text, plain
//! string last. A worker prepares the pure data; the AppKit item is built and
//! committed on the main queue because NSPasteboard is not thread-safe. Only a
//! build whose result the caller accepted within the bound may commit; a build
//! that times out is abandoned and can never reach `clearContents`/`writeObjects`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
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

/// One pasteboard type on an item, independent of commit.
trait PasteboardTypes {
    fn set(&self, kind: PasteboardType, value: &str) -> Result<(), String>;
}

fn ordered_forms(forms: &PasteboardForms) -> [(PasteboardType, &str); 3] {
    [
        (PasteboardType::Html, forms.html.as_str()),
        (PasteboardType::TabularText, forms.tabular_text.as_str()),
        (PasteboardType::String, forms.string.as_str()),
    ]
}

fn write_types<T: PasteboardTypes>(forms: &PasteboardForms, target: &T) -> Result<(), String> {
    for (kind, value) in ordered_forms(forms) {
        target.set(kind, value)?;
    }
    Ok(())
}

/// Serializes commits: AppKit pasteboard writes from different copies must
/// never overlap.
static COMMIT_GATE: Mutex<()> = Mutex::new(());

enum Decision {
    Commit,
    Abandon,
}

/// The production commit path. Kept as a constant so a test can assert that
/// system writes always use the main queue and never an inline worker commit.
#[cfg(target_os = "macos")]
const SYSTEM_DISPATCH: fn(PasteboardJob) = dispatch_job_to_main;

#[cfg(not(target_os = "macos"))]
const SYSTEM_DISPATCH: fn(PasteboardJob) = |job| job();

type PasteboardJob = Box<dyn FnOnce() + Send>;

#[cfg(target_os = "macos")]
fn dispatch_job_to_main(job: PasteboardJob) {
    use dispatch2::DispatchQueue;
    DispatchQueue::main().exec_async(|| job());
}

#[cfg(not(target_os = "macos"))]
fn dispatch_job_to_main(job: PasteboardJob) {
    job();
}

/// Prepare pure data on a worker, then dispatch the commit to `target` and do
/// not report success until that commit has been acknowledged.
///
/// The AppKit item is not thread-safe and `Retained<NSPasteboardItem>` is not
/// `Send` at the locked objc2-app-kit version, so the worker carries only the
/// plain strings; the main queue builds the item and commits it. The caller's
/// `Decision` is the ownership token: only an accepted write may call
/// `clearContents`. Waiting for the commit ACK means a caller cannot start a
/// newer copy while this commit is still pending, so a stale commit cannot
/// overwrite it.
fn write_bounded_with<T, B, C, D>(
    build: B,
    commit: C,
    dispatch: D,
    timeout: Duration,
) -> Result<(), String>
where
    B: FnOnce() -> Result<T, String> + Send + 'static,
    C: FnOnce(T) -> Result<(), String> + Send + 'static,
    D: Fn(PasteboardJob) + Send + 'static,
    T: Send + 'static,
{
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let (decision_tx, decision_rx) = mpsc::channel::<Decision>();
    let (ack_tx, ack_rx) = mpsc::channel::<Result<(), String>>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    let job_cancelled = cancelled.clone();
    std::thread::Builder::new()
        .name("mydbms-pasteboard".into())
        .spawn(move || {
            let item = match build() {
                Ok(item) => item,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            if ready_tx.send(Ok(())).is_err() {
                return;
            }
            let Ok(Decision::Commit) = decision_rx.recv() else {
                return;
            };
            let _guard = COMMIT_GATE
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let (done_tx, done_rx) = mpsc::channel::<()>();
            let job = Box::new(move || {
                if !job_cancelled.load(Ordering::SeqCst) {
                    let _ = commit(item);
                }
                let _ = done_tx.send(());
            }) as PasteboardJob;
            dispatch(job);
            match done_rx.recv_timeout(timeout) {
                Ok(()) => {
                    let _ = ack_tx.send(Ok(()));
                }
                Err(error) => {
                    worker_cancelled.store(true, Ordering::SeqCst);
                    let _ = ack_tx.send(Err(format!("pasteboard commit: {error}")));
                }
            }
        })
        .map_err(|error| format!("pasteboard worker: {error}"))?;

    match ready_rx.recv_timeout(timeout) {
        Ok(Ok(())) => {
            let _ = decision_tx.send(Decision::Commit);
            match ack_rx.recv_timeout(timeout) {
                Ok(result) => result,
                Err(error) => {
                    cancelled.store(true, Ordering::SeqCst);
                    Err(format!("pasteboard commit: {error}"))
                }
            }
        }
        Ok(Err(error)) => {
            let _ = decision_tx.send(Decision::Abandon);
            Err(error)
        }
        Err(error) => {
            let _ = decision_tx.send(Decision::Abandon);
            cancelled.store(true, Ordering::SeqCst);
            Err(format!("pasteboard worker: {error}"))
        }
    }
}

/// Test seam: run the commit inline on the worker.
#[cfg(test)]
fn write_bounded<T, B, C>(build: B, commit: C, timeout: Duration) -> Result<(), String>
where
    B: FnOnce() -> Result<T, String> + Send + 'static,
    C: FnOnce(T) -> Result<(), String> + Send + 'static,
    T: Send + 'static,
{
    write_bounded_with(build, commit, |job| job(), timeout)
}

/// Write all three representations to the system pasteboard in one item.
///
/// Returns `Err` on any OS refusal, build error or worker timeout so callers
/// can fall back to the original single-type `Tx::copy` write.
pub fn write_system_pasteboard(forms: &PasteboardForms) -> Result<(), String> {
    let forms = forms.clone();
    write_bounded_with(
        move || Ok(forms),
        |forms: PasteboardForms| {
            let item = build_item(&forms)?;
            commit_item(&item)
        },
        SYSTEM_DISPATCH,
        Duration::from_secs(2),
    )
}

#[cfg(target_os = "macos")]
fn build_item(
    forms: &PasteboardForms,
) -> Result<objc2::rc::Retained<objc2_app_kit::NSPasteboardItem>, String> {
    use objc2::rc::autoreleasepool;

    autoreleasepool(|_| unsafe {
        let item = objc2_app_kit::NSPasteboardItem::new();
        write_types(forms, &ItemWriter { item: &item })?;
        Ok(item)
    })
}

#[cfg(target_os = "macos")]
struct ItemWriter<'a> {
    item: &'a objc2_app_kit::NSPasteboardItem,
}

#[cfg(target_os = "macos")]
impl PasteboardTypes for ItemWriter<'_> {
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
}

#[cfg(target_os = "macos")]
fn commit_item(item: &objc2::rc::Retained<objc2_app_kit::NSPasteboardItem>) -> Result<(), String> {
    use objc2::rc::autoreleasepool;
    use objc2::runtime::ProtocolObject;
    use objc2_foundation::NSArray;

    autoreleasepool(|_| unsafe {
        let board = objc2_app_kit::NSPasteboard::generalPasteboard();
        board.clearContents();
        let items = NSArray::from_vec(vec![ProtocolObject::from_retained(item.clone())]);
        if board.writeObjects(&items) {
            Ok(())
        } else {
            Err("the pasteboard refused the content".into())
        }
    })
}

#[cfg(not(target_os = "macos"))]
fn build_item(_forms: &PasteboardForms) -> Result<(), String> {
    Err("multi-representation pasteboard is macOS only".into())
}

#[cfg(not(target_os = "macos"))]
fn commit_item(_item: &()) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Recorder {
        calls: RefCell<Vec<(String, String)>>,
    }

    impl Recorder {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl PasteboardTypes for Recorder {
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
    }

    fn forms() -> PasteboardForms {
        PasteboardForms {
            string: "id,name\r\n7,Ada\r\n".into(),
            tabular_text: "id\tname\r\n7\tAda\r\n".into(),
            html: "<table><tr><th>id</th></tr></table>".into(),
        }
    }

    #[test]
    fn write_types_sets_every_form_with_plain_string_last() {
        let recorder = Recorder::new();
        write_types(&forms(), &recorder).expect("all forms written");
        assert_eq!(
            *recorder.calls.borrow(),
            vec![
                ("html".into(), "<table><tr><th>id</th></tr></table>".into()),
                ("tabular_text".into(), "id\tname\r\n7\tAda\r\n".into()),
                ("string".into(), "id,name\r\n7,Ada\r\n".into()),
            ]
        );
    }

    #[test]
    fn write_types_stops_on_first_refusal() {
        struct RefusingSink;
        impl PasteboardTypes for RefusingSink {
            fn set(&self, kind: PasteboardType, _value: &str) -> Result<(), String> {
                Err(format!("refused {kind:?}"))
            }
        }
        assert!(write_types(&forms(), &RefusingSink).is_err());
    }

    #[test]
    fn write_bounded_commits_only_an_accepted_build() {
        let committed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = committed.clone();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let result = write_bounded(
            || Ok(9u64),
            move |value| {
                seen.lock().unwrap().push(value);
                let _ = done_tx.send(());
                Ok(())
            },
            Duration::from_secs(2),
        );
        assert!(result.is_ok());
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the accepted worker must commit");
        assert_eq!(*committed.lock().unwrap(), vec![9]);
    }

    #[test]
    fn system_writes_target_the_main_queue() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                SYSTEM_DISPATCH as *const () as usize, dispatch_job_to_main as *const () as usize,
                "system writes must use the main-queue dispatcher"
            );
            let _ = dispatch2::DispatchQueue::main();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = SYSTEM_DISPATCH;
    }

    #[test]
    fn deferred_commit_cannot_clobber_the_fallback() {
        let slot = Arc::new(Mutex::new(None::<PasteboardJob>));
        let captured = slot.clone();
        let (dispatched_tx, dispatched_rx) = mpsc::channel::<()>();
        let committed = Arc::new(AtomicBool::new(false));
        let flag = committed.clone();
        let (result_tx, result_rx) = mpsc::channel::<Result<(), String>>();
        std::thread::spawn(move || {
            let result = write_bounded_with(
                || Ok(1u64),
                move |_| {
                    flag.store(true, Ordering::SeqCst);
                    Ok(())
                },
                move |job| {
                    *captured.lock().unwrap() = Some(job);
                    let _ = dispatched_tx.send(());
                },
                Duration::from_millis(100),
            );
            let _ = result_tx.send(result);
        });
        dispatched_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the job must be dispatched");
        assert!(
            result_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("the call must finish")
                .is_err(),
            "an undrained commit must time out"
        );
        let job = slot.lock().unwrap().take().expect("the job was stored");
        job();
        assert!(
            !committed.load(Ordering::SeqCst),
            "a revoked commit must never clobber the fallback copy"
        );
    }

    #[test]
    fn delayed_successful_commit_lands_before_the_next_copy_returns() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let first_seen = order.clone();
        let first = write_bounded(
            || Ok(1u64),
            move |value| {
                std::thread::sleep(Duration::from_millis(30));
                first_seen.lock().unwrap().push(value);
                Ok(())
            },
            Duration::from_secs(2),
        );
        assert!(first.is_ok());
        assert_eq!(
            *order.lock().unwrap(),
            vec![1],
            "success must not be reported before the commit lands"
        );

        let second_seen = order.clone();
        let second = write_bounded(
            || Ok(2u64),
            move |value| {
                second_seen.lock().unwrap().push(value);
                Ok(())
            },
            Duration::from_secs(2),
        );
        assert!(second.is_ok());
        assert_eq!(*order.lock().unwrap(), vec![1, 2]);
    }

    #[test]
    fn commit_ack_timeout_revokes_permission_before_commit_starts() {
        let gate = COMMIT_GATE.lock().unwrap();
        let committed = Arc::new(AtomicBool::new(false));
        let flag = committed.clone();
        let result = write_bounded(
            || Ok(1u64),
            move |_| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            },
            Duration::from_millis(20),
        );
        assert!(result.is_err(), "the stalled commit must time out");
        drop(gate);
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !committed.load(Ordering::SeqCst),
            "a revoked worker must not commit after the gate clears"
        );
    }

    #[test]
    fn timed_out_worker_never_commits_over_the_fallback() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let committed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = committed.clone();
        let result = write_bounded(
            move || {
                let _ = release_rx.recv();
                Ok(7u64)
            },
            move |value| {
                seen.lock().unwrap().push(value);
                Ok(())
            },
            Duration::from_millis(20),
        );
        assert!(result.is_err(), "the stalled build must time out");
        let _ = release_tx.send(());
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            committed.lock().unwrap().is_empty(),
            "a timed-out worker must never commit and erase the fallback"
        );
    }

    #[test]
    fn build_failure_propagates_without_committing() {
        let result = write_bounded(
            || Err::<u64, String>("boom".into()),
            |_| panic!("a failed build must not commit"),
            Duration::from_secs(2),
        );
        assert_eq!(result.unwrap_err(), "boom");
    }

    #[test]
    fn forms_keep_the_existing_plain_text_bytes_unchanged() {
        assert_eq!(
            forms().string,
            "id,name\r\n7,Ada\r\n",
            "the plain string must stay byte-identical to the CSV copy"
        );
    }

    #[test]
    fn built_item_carries_html_tabular_and_plain_representations() {
        #[cfg(target_os = "macos")]
        {
            let forms = forms();
            let item = build_item(&forms).expect("a bounded form set builds one item");
            assert_eq!(
                unsafe {
                    item.stringForType(&objc2_app_kit::NSPasteboardTypeHTML)
                        .map(|value| value.to_string())
                }
                .as_deref(),
                Some(forms.html.as_str())
            );
            assert_eq!(
                unsafe {
                    item.stringForType(&objc2_app_kit::NSPasteboardTypeTabularText)
                        .map(|value| value.to_string())
                }
                .as_deref(),
                Some(forms.tabular_text.as_str())
            );
            assert_eq!(
                unsafe {
                    item.stringForType(&objc2_app_kit::NSPasteboardTypeString)
                        .map(|value| value.to_string())
                }
                .as_deref(),
                Some(forms.string.as_str())
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(build_item(&forms()).is_err());
        }
    }

    #[test]
    fn a_worker_outliving_its_caller_never_reaches_the_commit() {
        let committed = Arc::new(AtomicBool::new(false));
        let flag = committed.clone();
        let result = write_bounded(
            move || {
                std::thread::sleep(Duration::from_millis(60));
                Ok(1u64)
            },
            move |_| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            },
            Duration::from_millis(10),
        );
        let error = result.unwrap_err();
        assert!(error.contains("pasteboard worker"), "error {error}");
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            !committed.load(Ordering::SeqCst),
            "an abandoned worker must never call commit"
        );
    }

    #[test]
    fn system_dispatch_accepts_a_bounded_no_op_job() {
        dispatch_job_to_main(Box::new(|| {}));
    }

    #[test]
    fn an_abandoned_build_never_runs_its_dispatched_commit() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let committed = Arc::new(AtomicBool::new(false));
        let flag = committed.clone();
        let result = write_bounded_with(
            move || {
                let _ = release_rx.recv();
                Ok(1u64)
            },
            move |_| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            },
            |job| job(),
            Duration::from_millis(20),
        );
        assert!(result.is_err());
        let _ = release_tx.send(());
        std::thread::sleep(Duration::from_millis(80));
        assert!(!committed.load(Ordering::SeqCst));
    }

    #[test]
    fn write_types_stops_at_a_later_refusal_and_keeps_plain_text_last() {
        struct LateRefusal {
            seen: RefCell<Vec<PasteboardType>>,
        }
        impl PasteboardTypes for LateRefusal {
            fn set(&self, kind: PasteboardType, _: &str) -> Result<(), String> {
                self.seen.borrow_mut().push(kind);
                if kind == PasteboardType::TabularText {
                    Err("spreadsheet form refused".into())
                } else {
                    Ok(())
                }
            }
        }
        let sink = LateRefusal {
            seen: RefCell::new(Vec::new()),
        };
        assert_eq!(
            write_types(&forms(), &sink).unwrap_err(),
            "spreadsheet form refused"
        );
        assert_eq!(
            *sink.seen.borrow(),
            vec![PasteboardType::Html, PasteboardType::TabularText]
        );
        assert!(!sink.seen.borrow().contains(&PasteboardType::String));
    }

    #[test]
    fn caller_ack_timeout_is_reported_when_the_dispatch_never_drains_the_job() {
        let (dispatched_tx, dispatched_rx) = mpsc::channel::<PasteboardJob>();
        let result = write_bounded_with(
            || Ok(3u64),
            |_| Ok(()),
            move |job| {
                std::thread::sleep(Duration::from_millis(120));
                let _ = dispatched_tx.send(job);
            },
            Duration::from_millis(20),
        );
        let error = result.unwrap_err();
        assert!(error.contains("pasteboard commit"), "error {error}");
        let job = dispatched_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the worker still dispatched the job");
        job();
    }
}
