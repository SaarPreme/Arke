//! A file's Title and Subject from the Windows property system, as File Explorer's Title and
//! Subject columns show them: whatever the property handler registered for the file type knows
//! (Word, Excel and PowerPoint documents, PDFs with a handler, pictures, music).
//!
//! Like [`super::media_info`], this loads property handlers that may be a third party's and may
//! hang or crash on a damaged file: Arke calls it only in its thumbnail host process
//! (`thumb_host.rs`).

use std::path::Path;

use arke_core::media_info::DocProps;
use arke_core::wide;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{PKEY_Subject, PKEY_Title};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_BESTEFFORT, IPropertyStore, SHGetPropertyStoreFromParsingName,
};
use windows::core::{BSTR, PCWSTR};

use crate::windows::fileops::Com;

/// Longest text kept of either value; a column shows far less.
const MAX_CHARS: usize = 512;

/// The Title and Subject Windows has for the file at `path`; `None` when it has neither (no
/// property handler, nothing set, or a handler that failed).
pub fn doc_props(path: &Path) -> Option<DocProps> {
    let _com = Com::init().ok()?;
    let w = wide(path.as_os_str());
    // SAFETY: COM is initialized on this thread; w is NUL-terminated and outlives the call.
    let store: IPropertyStore =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, GPS_BESTEFFORT) }
            .ok()?;
    let text = |key: PROPERTYKEY| -> String {
        // SAFETY: a COM call on the store made above; key outlives it.
        let value: Option<PROPVARIANT> = unsafe { store.GetValue(&raw const key) }.ok();
        value
            .and_then(|value| BSTR::try_from(&value).ok())
            .map(|text| clean(&text.to_string()))
            .unwrap_or_default()
    };
    let props = DocProps {
        title: text(PKEY_Title),
        subject: text(PKEY_Subject),
    };
    (!props.is_empty()).then_some(props)
}

/// One line, trimmed and capped: a title may hold line breaks or tabs.
fn clean(text: &str) -> String {
    let one_line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_CHARS)
        .collect();
    one_line.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Line breaks become spaces, the ends are trimmed.
    #[test]
    fn values_are_one_trimmed_line() {
        assert_eq!(clean("  Bericht\r\nTeil 2\t "), "Bericht  Teil 2");
    }

    /// A file that doesn't exist has nothing to say.
    #[test]
    fn a_missing_file_has_no_title() {
        assert_eq!(doc_props(Path::new(r"C:\no\such\report.docx")), None);
    }
}
