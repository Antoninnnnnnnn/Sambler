//! Literal body insertion through the Office object model. Never uses
//! Application.ActiveDocument, which can belong to a different Word window.

use std::{mem::ManuallyDrop, ptr, thread, time::Duration};
use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::{
                CLSIDFromProgID, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPPARAMS,
                IDispatch,
            },
            Ole::GetActiveObject,
            Variant::{
                VARIANT, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_I4, VariantClear, VariantToInt32,
            },
        },
        UI::{
            Accessibility::AccessibleObjectFromWindow,
            WindowsAndMessaging::{GA_ROOT, GetAncestor},
        },
    },
    core::{BSTR, GUID, HRESULT, IUnknown, Interface, PCWSTR, w},
};
use zeroize::Zeroize;

const OBJID_NATIVEOM: u32 = (-16i32) as u32;
const WD_SELECTION_IP: i32 = 1;
const WD_MAIN_TEXT_STORY: i32 = 1;
const WD_NO_PROTECTION: i32 = -1;
const OL_MAIL: i32 = 43;

/// COM `RPC_E_CALL_REJECTED` (`0x80010001`) and `RPC_E_SERVERCALL_RETRYLATER`
/// (`0x8001010A`): Office refused the call before executing it (e.g. busy
/// painting, spellchecking or showing a dialog). Safe to retry boundedly.
const RPC_E_CALL_REJECTED: HRESULT = HRESULT(0x8001_0001u32 as i32);
const RPC_E_SERVERCALL_RETRYLATER: HRESULT = HRESULT(0x8001_010Au32 as i32);
const CALL_REJECTED_RETRIES: usize = 3;
const CALL_REJECTED_DELAY: Duration = Duration::from_millis(25);

fn refused_before_execution(error: &windows::core::Error) -> bool {
    matches!(
        error.code(),
        RPC_E_CALL_REJECTED | RPC_E_SERVERCALL_RETRYLATER
    )
}

#[derive(Default)]
struct Value(VARIANT);
impl Drop for Value {
    fn drop(&mut self) {
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}
impl Value {
    fn dispatch(&self) -> Option<IDispatch> {
        unsafe {
            let data = &self.0.Anonymous.Anonymous;
            if data.vt != VT_DISPATCH {
                return None;
            }
            data.Anonymous.pdispVal.as_ref().cloned()
        }
    }
    fn boolean(&self) -> Option<bool> {
        unsafe {
            let data = &self.0.Anonymous.Anonymous;
            (data.vt == VT_BOOL).then(|| data.Anonymous.boolVal.0 != 0)
        }
    }
    fn int(&self) -> Option<i32> {
        unsafe { VariantToInt32(&self.0) }.ok()
    }
}

struct TextArg(Value);
impl TextArg {
    fn new(text: &[u16]) -> Option<Self> {
        let string = BSTR::from_wide(text);
        if text.len() != string.len() {
            return None;
        }
        let mut value = Value::default();
        unsafe {
            let data = &mut *value.0.Anonymous.Anonymous;
            data.vt = VT_BSTR;
            data.Anonymous.bstrVal = ManuallyDrop::new(string);
        }
        Some(Self(value))
    }
}
impl Drop for TextArg {
    fn drop(&mut self) {
        // This BSTR is exclusively owned here. Word may have its own COM copy.
        unsafe {
            let string = &self.0.0.Anonymous.Anonymous.Anonymous.bstrVal;
            if !string.is_empty() {
                std::slice::from_raw_parts_mut(string.as_ptr().cast_mut(), string.len()).zeroize();
            }
        }
    }
}

fn name_id(object: &IDispatch, member: PCWSTR) -> Option<i32> {
    for attempt in 0..=CALL_REJECTED_RETRIES {
        let mut id = 0;
        match unsafe { object.GetIDsOfNames(&GUID::zeroed(), &member, 1, 0, &mut id) } {
            Ok(()) => return Some(id),
            Err(err) if refused_before_execution(&err) && attempt < CALL_REJECTED_RETRIES => {
                thread::sleep(CALL_REJECTED_DELAY);
            }
            Err(_) => return None,
        }
    }
    None
}

fn invoke_once(
    object: &IDispatch,
    id: i32,
    kind: DISPATCH_FLAGS,
    args: &mut [VARIANT],
) -> windows::core::Result<Value> {
    let params = DISPPARAMS {
        rgvarg: if args.is_empty() {
            ptr::null_mut()
        } else {
            args.as_mut_ptr()
        },
        cArgs: args.len() as u32,
        ..Default::default()
    };
    let mut result = Value::default();
    unsafe {
        object.Invoke(
            id,
            &GUID::zeroed(),
            0,
            kind,
            &params,
            Some(&mut result.0),
            None,
            None,
        )
    }?;
    Ok(result)
}

fn invoke(
    object: &IDispatch,
    id: i32,
    kind: DISPATCH_FLAGS,
    args: &mut [VARIANT],
) -> windows::core::Result<Value> {
    let mut attempt = 0;
    loop {
        match invoke_once(object, id, kind, args) {
            Err(err) if refused_before_execution(&err) && attempt < CALL_REJECTED_RETRIES => {
                attempt += 1;
                thread::sleep(CALL_REJECTED_DELAY);
            }
            other => return other,
        }
    }
}

fn prop(object: &IDispatch, member: PCWSTR) -> Option<Value> {
    invoke(
        object,
        name_id(object, member)?,
        DISPATCH_PROPERTYGET,
        &mut [],
    )
    .ok()
}

fn native_window(body: HWND) -> Option<IDispatch> {
    let mut raw = ptr::null_mut();
    unsafe { AccessibleObjectFromWindow(body, OBJID_NATIVEOM, &IDispatch::IID, &mut raw) }.ok()?;
    if raw.is_null() {
        return None;
    }
    Some(unsafe { IDispatch::from_raw(raw) })
}

fn same_object(left: &IDispatch, right: &IDispatch) -> bool {
    match (left.cast::<IUnknown>(), right.cast::<IUnknown>()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn is_unsent_mail(item: &IDispatch) -> bool {
    prop(item, w!("Class")).and_then(|v| v.int()) == Some(OL_MAIL)
        && prop(item, w!("Sent")).and_then(|v| v.boolean()) == Some(false)
}

/// Checks whether `document` is the `WordEditor` of either:
/// 1. Outlook classic's `ActiveInspector` (pop-out compose/reply window), or
/// 2. Outlook classic's `ActiveExplorer().ActiveInlineResponseWordEditor`
///    (inline reply/forward inside the reading pane).
fn matches_outlook_document(document: &IDispatch) -> bool {
    // Never launches Outlook or creates, saves, or sends an item.
    let Ok(clsid) = (unsafe { CLSIDFromProgID(w!("Outlook.Application")) }) else {
        return false;
    };
    let mut object = None;
    if unsafe { GetActiveObject(&clsid, None, &mut object) }.is_err() {
        return false;
    }
    let Some(app) = object.and_then(|o| o.cast::<IDispatch>().ok()) else {
        return false;
    };

    // 1. Pop-out compose window (`ActiveInspector`).
    if let Some(inspector) = prop(&app, w!("ActiveInspector")).and_then(|v| v.dispatch())
        && let Some(item) = prop(&inspector, w!("CurrentItem")).and_then(|v| v.dispatch())
        && is_unsent_mail(&item)
        && let Some(is_word_mail) = name_id(&inspector, w!("IsWordMail"))
        && invoke(&inspector, is_word_mail, DISPATCH_METHOD, &mut [])
            .ok()
            .and_then(|v| v.boolean())
            == Some(true)
        && let Some(editor) = prop(&inspector, w!("WordEditor")).and_then(|v| v.dispatch())
        && same_object(document, &editor)
    {
        return true;
    }

    // 2. Inline response in the main Explorer reading pane.
    if let Some(explorer) = prop(&app, w!("ActiveExplorer")).and_then(|v| v.dispatch())
        && let Some(inline_editor) =
            prop(&explorer, w!("ActiveInlineResponseWordEditor")).and_then(|v| v.dispatch())
        && same_object(document, &inline_editor)
        && let Some(item) = prop(&explorer, w!("ActiveInlineResponse")).and_then(|v| v.dispatch())
    {
        return is_unsent_mail(&item);
    }

    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OfficeKind {
    Word,
    Outlook,
}

pub(super) struct BodyCaret {
    kind: OfficeKind,
    document: IDispatch,
    index: i32,
}

impl BodyCaret {
    pub(super) fn same_document(&self, other: &Self) -> bool {
        self.kind == other.kind && same_object(&self.document, &other.document)
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        self.index == other.index && self.same_document(other)
    }
}

pub(super) enum CaretResult {
    /// Qualified main-text insertion point in Word or Outlook WordEditor.
    Ready(BodyCaret, IDispatch, IDispatch),
    /// Document is read-only or protected: must refuse without fallback.
    ReadOnly,
    /// Selection is non-empty: must refuse as Selection without fallback.
    Selection,
    /// Non-main story (comment, header, footer, text box) or WordEditor
    /// unavailable: caller may fall back cleanly to UIA/Paste.
    /// `verified_writable` is `true` when COM already proved the document is
    /// neither read-only nor protected.
    Fallback { verified_writable: bool },
}

pub(super) fn caret(kind: OfficeKind, root: HWND, focused_body: HWND) -> CaretResult {
    let Some(window) = native_window(focused_body) else {
        return CaretResult::Fallback {
            verified_writable: false,
        };
    };
    let Some(hwnd_int) = prop(&window, w!("Hwnd")).and_then(|v| v.int()) else {
        return CaretResult::Fallback {
            verified_writable: false,
        };
    };
    let hwnd = HWND(hwnd_int as u32 as usize as _);
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != root {
        return CaretResult::Fallback {
            verified_writable: false,
        };
    }
    let Some(document) = prop(&window, w!("Document")).and_then(|v| v.dispatch()) else {
        return CaretResult::Fallback {
            verified_writable: false,
        };
    };
    if kind == OfficeKind::Outlook && !matches_outlook_document(&document) {
        return CaretResult::Fallback {
            verified_writable: false,
        };
    }
    let Some(read_only) = prop(&document, w!("ReadOnly")).and_then(|v| v.boolean()) else {
        return CaretResult::Fallback {
            verified_writable: false,
        };
    };
    let Some(protection) = prop(&document, w!("ProtectionType")).and_then(|v| v.int()) else {
        return CaretResult::Fallback {
            verified_writable: false,
        };
    };
    if read_only || protection != WD_NO_PROTECTION {
        return CaretResult::ReadOnly;
    }
    let Some(selection) = prop(&window, w!("Selection")).and_then(|v| v.dispatch()) else {
        return CaretResult::Fallback {
            verified_writable: true,
        };
    };
    let Some(sel_type) = prop(&selection, w!("Type")).and_then(|v| v.int()) else {
        return CaretResult::Fallback {
            verified_writable: true,
        };
    };
    if sel_type != WD_SELECTION_IP {
        return CaretResult::Selection;
    }
    let Some(range) = prop(&selection, w!("Range")).and_then(|v| v.dispatch()) else {
        return CaretResult::Fallback {
            verified_writable: true,
        };
    };
    let Some(index) = prop(&range, w!("Start")).and_then(|v| v.int()) else {
        return CaretResult::Fallback {
            verified_writable: true,
        };
    };
    let Some(end) = prop(&range, w!("End")).and_then(|v| v.int()) else {
        return CaretResult::Fallback {
            verified_writable: true,
        };
    };
    if index < 0 || index != end {
        return CaretResult::Selection;
    }
    // Non-main stories (comments, headers, footers, footnotes, text boxes)
    // fall back cleanly to UIA/Paste instead of outright refusal.
    if prop(&range, w!("StoryType")).and_then(|v| v.int()) != Some(WD_MAIN_TEXT_STORY) {
        return CaretResult::Fallback {
            verified_writable: true,
        };
    }
    CaretResult::Ready(
        BodyCaret {
            kind,
            document,
            index,
        },
        range,
        selection,
    )
}

pub(super) enum Write {
    Delivered,
    NotStarted,
    Uncertain,
}

pub(super) fn write(
    saved: &BodyCaret,
    root: HWND,
    body: HWND,
    text: &[u16],
    begin: impl FnOnce() -> bool,
    still_focused: impl Fn() -> bool,
) -> Write {
    let CaretResult::Ready(now, range, selection) = caret(saved.kind, root, body) else {
        return Write::NotStarted;
    };
    if !saved.same(&now) {
        return Write::NotStarted;
    }
    let Some(insert) = name_id(&range, w!("InsertAfter")) else {
        return Write::NotStarted;
    };
    let Some(set_range) = name_id(&selection, w!("SetRange")) else {
        return Write::NotStarted;
    };
    let Some(mut arg) = TextArg::new(text) else {
        return Write::NotStarted;
    };
    // The range is anchored in this one document, not the global selection.
    // One call supplies the entire literal and produces one native undo action.
    if !begin() {
        return Write::NotStarted;
    }

    // Retry only the two codes by which COM guarantees that the server refused
    // the call before executing InsertAfter.
    let mut attempt = 0;
    loop {
        match invoke_once(
            &range,
            insert,
            DISPATCH_METHOD,
            std::slice::from_mut(&mut arg.0.0),
        ) {
            Ok(_) => break,
            Err(err) if refused_before_execution(&err) && attempt < CALL_REJECTED_RETRIES => {
                attempt += 1;
                thread::sleep(CALL_REJECTED_DELAY);
                if !still_focused() {
                    return Write::NotStarted;
                }
            }
            Err(_) => return Write::Uncertain,
        }
    }

    // InsertAfter expands this document-bound range but does not move the
    // window's Selection. SetRange is navigation, not a second text edit.
    let Some(end) = prop(&range, w!("End")).and_then(|v| v.int()) else {
        return Write::Uncertain;
    };
    let CaretResult::Ready(current, _, current_selection) = caret(saved.kind, root, body) else {
        return Write::Uncertain;
    };
    if !same_object(&saved.document, &current.document)
        || !same_object(&selection, &current_selection)
        || (current.index != saved.index && current.index != end)
        || end <= saved.index
        || !still_focused()
    {
        return Write::Uncertain;
    }
    if current.index == end {
        return Write::Delivered;
    }
    let mut args = [VARIANT::default(), VARIANT::default()];
    for arg in &mut args {
        unsafe {
            let data = &mut *arg.Anonymous.Anonymous;
            data.vt = VT_I4;
            data.Anonymous.lVal = end;
        }
    }
    match invoke(&selection, set_range, DISPATCH_METHOD, &mut args) {
        Ok(_) => Write::Delivered,
        Err(_) => Write::Uncertain,
    }
}
