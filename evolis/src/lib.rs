use std::ffi::NulError;
use std::fmt;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::ffi::{CStr, CString, c_char};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::mem::MaybeUninit;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::ptr::NonNull;

/// Errors returned by the safe `evolis` wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The printer name contained an interior NUL byte.
    InvalidPrinterName(NulError),
    /// A file path was not valid UTF-8 or contained an interior NUL byte.
    InvalidPath(String),
    /// `evolis_open` returned a null pointer.
    OpenFailed { name: String },
    /// A `libevolis` call returned a non-zero error code.
    Sdk { code: i32, message: String },
    /// This target OS is not configured yet.
    UnsupportedPlatform,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidPrinterName(err) => write!(f, "invalid printer name: {err}"),
            Error::InvalidPath(path) => write!(f, "invalid path: {path}"),
            Error::OpenFailed { name } => write!(f, "failed to open printer '{name}'"),
            Error::Sdk { code, message } => write!(f, "libevolis error {code}: {message}"),
            Error::UnsupportedPlatform => {
                write!(f, "evolis is not supported on this target OS yet")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::InvalidPrinterName(err) => Some(err),
            _ => None,
        }
    }
}

impl From<NulError> for Error {
    fn from(err: NulError) -> Self {
        Error::InvalidPrinterName(err)
    }
}

/// Owned snapshot of `evolis_info_t`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterInfo {
    pub name: String,
    pub mark_name: String,
    pub model_name: String,
    pub model_id: u32,
    pub fw_version: String,
    pub serial_number: String,
    pub print_head_kit_number: String,
    pub zone: String,
    pub has_flip: bool,
    pub has_ethernet: bool,
    pub has_wifi: bool,
    pub has_laminator: bool,
    pub has_laminator2: bool,
    pub has_mag_enc: bool,
    pub has_smart_enc: bool,
    pub has_contactless_enc: bool,
    pub has_lcd: bool,
    pub has_scanner: bool,
    pub is_retransfer: bool,
}

/// Owned snapshot of `evolis_ribbon_t`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RibbonInfo {
    pub description: String,
    pub zone: String,
    pub type_code: i32,
    pub type_name: String,
    pub capacity: i32,
    pub remaining: i32,
    pub progress: i32,
    pub product_code: String,
    pub batch_number: u32,
    pub build_at: String,
    pub serial_number: String,
}

/// Owned snapshot of major and minor state from `evolis_get_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterState {
    pub major_code: i32,
    pub major_name: String,
    pub minor_code: i32,
    pub minor_name: String,
}

/// Card face selector for printing (`evolis_face_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Front,
    Back,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl Face {
    fn to_sys(self) -> evolis_sys::evolis_face_t {
        match self {
            Face::Front => evolis_sys::evolis_face_e_EVOLIS_FA_FRONT,
            Face::Back => evolis_sys::evolis_face_e_EVOLIS_FA_BACK,
        }
    }
}

/// Safe handle to an open Evolis printer connection.
///
/// The connection is automatically closed via `evolis_close` when dropped.
pub struct Connection {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    handle: NonNull<evolis_sys::evolis_t>,
}

impl Connection {
    /// Open a connection to the printer identified by `name`.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn open(name: &str) -> Result<Self, Error> {
        let c_name = CString::new(name)?;
        // Safety: `c_name` is a valid NUL-terminated C string that outlives
        // this call. We immediately check for null via `NonNull::new`.
        let raw = unsafe { evolis_sys::evolis_open(c_name.as_ptr()) };
        let handle = NonNull::new(raw).ok_or_else(|| Error::OpenFailed {
            name: name.to_owned(),
        })?;
        Ok(Self { handle })
    }

    /// Open a connection on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn open(_name: &str) -> Result<Self, Error> {
        Err(Error::UnsupportedPlatform)
    }

    /// Read printer hardware/firmware information.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn info(&mut self) -> Result<PrinterInfo, Error> {
        let mut raw = MaybeUninit::<evolis_sys::evolis_info_t>::zeroed();
        // Safety: `self.handle` is a valid, open printer handle and
        // `raw.as_mut_ptr()` points to writable, aligned storage for `evolis_info_t`.
        let rc = unsafe { evolis_sys::evolis_get_info(self.handle.as_ptr(), raw.as_mut_ptr()) };
        check_rc(rc)?;
        // Safety: `evolis_get_info` returned 0 (OK), and `raw` was zero-initialized
        // before the call, so all fields hold valid bit patterns.
        let info = unsafe { raw.assume_init() };

        Ok(PrinterInfo {
            name: c_buf_to_string(&info.name),
            mark_name: c_buf_to_string(&info.markName),
            model_name: c_buf_to_string(&info.modelName),
            model_id: info.modelId,
            fw_version: c_buf_to_string(&info.fwVersion),
            serial_number: c_buf_to_string(&info.serialNumber),
            print_head_kit_number: c_buf_to_string(&info.printHeadKitNumber),
            zone: c_buf_to_string(&info.zone),
            has_flip: info.hasFlip,
            has_ethernet: info.hasEthernet,
            has_wifi: info.hasWifi,
            has_laminator: info.hasLaminator,
            has_laminator2: info.hasLaminator2,
            has_mag_enc: info.hasMagEnc,
            has_smart_enc: info.hasSmartEnc,
            has_contactless_enc: info.hasContactLessEnc,
            has_lcd: info.hasLcd,
            has_scanner: info.hasScanner,
            is_retransfer: info.isRetransfer,
        })
    }

    /// Read printer information on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn info(&mut self) -> Result<PrinterInfo, Error> {
        Err(Error::UnsupportedPlatform)
    }

    /// Read information about the currently installed ribbon.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn ribbon(&mut self) -> Result<RibbonInfo, Error> {
        let mut raw = MaybeUninit::<evolis_sys::evolis_ribbon_t>::zeroed();
        // Safety: `self.handle` is a valid, open printer handle and
        // `raw.as_mut_ptr()` points to writable, aligned storage for `evolis_ribbon_t`.
        let rc = unsafe { evolis_sys::evolis_get_ribbon(self.handle.as_ptr(), raw.as_mut_ptr()) };
        check_rc(rc)?;
        // Safety: `evolis_get_ribbon` returned 0 (OK), and `raw` was zero-initialized
        // before the call, so all fields hold valid bit patterns.
        let ribbon = unsafe { raw.assume_init() };
        // Safety: `evolis_get_ribbon_name` returns a pointer to a static C string
        // (or null), and `c_str_ptr_to_string` checks for null.
        let type_name =
            unsafe { c_str_ptr_to_string(evolis_sys::evolis_get_ribbon_name(ribbon.type_)) };

        Ok(RibbonInfo {
            description: c_buf_to_string(&ribbon.description),
            zone: c_buf_to_string(&ribbon.zone),
            type_code: ribbon.type_,
            type_name,
            capacity: ribbon.capacity,
            remaining: ribbon.remaining,
            progress: ribbon.progress,
            product_code: c_buf_to_string(&ribbon.productCode),
            batch_number: ribbon.batchNumber,
            build_at: c_buf_to_string(&ribbon.buildAt),
            serial_number: c_buf_to_string(&ribbon.serialNumber),
        })
    }

    /// Read ribbon information on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn ribbon(&mut self) -> Result<RibbonInfo, Error> {
        Err(Error::UnsupportedPlatform)
    }

    /// Read the printer's current major and minor state.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn state(&mut self) -> Result<PrinterState, Error> {
        let mut major = MaybeUninit::<evolis_sys::evolis_major_state_t>::zeroed();
        let mut minor = MaybeUninit::<evolis_sys::evolis_minor_state_t>::zeroed();
        // Safety: `self.handle` is a valid, open printer handle and both output
        // pointers point to writable, aligned storage for their enum types.
        let rc = unsafe {
            evolis_sys::evolis_get_state(
                self.handle.as_ptr(),
                major.as_mut_ptr(),
                minor.as_mut_ptr(),
            )
        };
        check_rc(rc)?;
        // Safety: `evolis_get_state` returned 0 (OK) and wrote both states;
        // both were zero-initialized beforehand.
        let major = unsafe { major.assume_init() };
        let minor = unsafe { minor.assume_init() };

        // Safety: `evolis_get_major_string` returns a static C string or null,
        // and `c_str_ptr_to_string` checks for null.
        let major_name = unsafe { c_str_ptr_to_string(evolis_sys::evolis_get_major_string(major)) };
        // Safety: `evolis_get_minor_string` returns a static C string or null,
        // and `c_str_ptr_to_string` checks for null.
        let minor_name = unsafe { c_str_ptr_to_string(evolis_sys::evolis_get_minor_string(minor)) };

        Ok(PrinterState {
            major_code: major as i32,
            major_name,
            minor_code: minor as i32,
            minor_name,
        })
    }

    /// Read printer state on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn state(&mut self) -> Result<PrinterState, Error> {
        Err(Error::UnsupportedPlatform)
    }

    /// Initialize a new printing session on the printer (`evolis_print_init`).
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn print_init(&mut self) -> Result<(), Error> {
        // Safety: `self.handle` is a valid, open printer handle.
        let rc = unsafe { evolis_sys::evolis_print_init(self.handle.as_ptr()) };
        check_rc(rc)
    }

    /// Initialize a printing session on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn print_init(&mut self) -> Result<(), Error> {
        Err(Error::UnsupportedPlatform)
    }

    /// Clear all settings and images from the current printing session (`evolis_print_clear`).
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn print_clear(&mut self) {
        // Safety: `self.handle` is a valid, open printer handle.
        unsafe { evolis_sys::evolis_print_clear(self.handle.as_ptr()) };
    }

    /// Clear the printing session on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn print_clear(&mut self) {}

    /// Set the image file path to print on `face` (`evolis_print_set_imagep`).
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn print_set_image_path(&mut self, face: Face, path: &Path) -> Result<(), Error> {
        let path_str = path
            .to_str()
            .ok_or_else(|| Error::InvalidPath(path.display().to_string()))?;
        let c_path =
            CString::new(path_str).map_err(|_| Error::InvalidPath(path.display().to_string()))?;
        // Safety: `self.handle` is a valid, open printer handle and `c_path` is a
        // valid NUL-terminated C string that outlives this call.
        let rc = unsafe {
            evolis_sys::evolis_print_set_imagep(
                self.handle.as_ptr(),
                face.to_sys(),
                c_path.as_ptr(),
            )
        };
        check_rc(rc)
    }

    /// Set the image file path on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn print_set_image_path(
        &mut self,
        _face: Face,
        _path: &std::path::Path,
    ) -> Result<(), Error> {
        Err(Error::UnsupportedPlatform)
    }

    /// Execute the configured print session with a timeout in **seconds**
    /// (`evolis_print_exect`, per `evolis.h`).
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn print_exec_timeout(&mut self, timeout_secs: i32) -> Result<(), Error> {
        // Safety: `self.handle` is a valid, open printer handle.
        let rc = unsafe { evolis_sys::evolis_print_exect(self.handle.as_ptr(), timeout_secs) };
        check_rc(rc)
    }

    /// Execute the print session on an unsupported target OS.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn print_exec_timeout(&mut self, _timeout_secs: i32) -> Result<(), Error> {
        Err(Error::UnsupportedPlatform)
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl Drop for Connection {
    fn drop(&mut self) {
        // Safety: `self.handle` was returned non-null by `evolis_open` and is
        // only closed here, once, when `Connection` is dropped.
        unsafe { evolis_sys::evolis_close(self.handle.as_ptr()) };
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn check_rc(code: i32) -> Result<(), Error> {
    if code == 0 {
        return Ok(());
    }
    // Safety: `evolis_get_error_name` returns a pointer to a static C string
    // (or null), and `c_str_ptr_to_string` checks for null.
    let message = unsafe { c_str_ptr_to_string(evolis_sys::evolis_get_error_name(code)) };
    Err(Error::Sdk { code, message })
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn c_buf_to_string(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&ch| ch != 0)
        .map(|&ch| ch as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// # Safety
/// If `ptr` is non-null, it must point to a valid, NUL-terminated C string
/// that remains valid for the duration of this call.
#[cfg(any(target_os = "linux", target_os = "windows"))]
unsafe fn c_str_ptr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // Safety: Caller guarantees a non-null `ptr` points to a valid
    // NUL-terminated C string for the duration of this call.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_rejects_interior_nul() {
        let result = Connection::open("bad\0name");
        assert!(matches!(result, Err(Error::InvalidPrinterName(_))));
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn c_buf_stops_at_first_nul() {
        let buf: [c_char; 5] = [b'H' as c_char, b'i' as c_char, 0, b'!' as c_char, 0];
        assert_eq!(c_buf_to_string(&buf), "Hi");
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn c_buf_without_nul_converts_all_bytes() {
        let buf: [c_char; 3] = [b'A' as c_char, b'B' as c_char, b'C' as c_char];
        assert_eq!(c_buf_to_string(&buf), "ABC");
    }
}
