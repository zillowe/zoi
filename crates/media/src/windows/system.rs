//! Windows' functions, each behind a safe one.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_FILES, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_LISTENING, INVALID_HANDLE_VALUE, LocalFree, WAIT_TIMEOUT
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FindFirstVolumeW, FindNextVolumeW,
    FindVolumeClose, GetDriveTypeW, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, PIPE_ACCESS_DUPLEX,
    QueryDosDeviceW
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_WAIT, SetNamedPipeHandleState
};
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState
};
use windows_sys::Win32::System::ProcessStatus::{
    ENUM_PAGE_FILE_INFORMATION, K32EnumPageFilesW
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemDirectoryW, GetSystemWindowsDirectoryW
};
use windows_sys::Win32::System::Threading::{
    GetProcessId, WaitForSingleObject
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW, ShellExecuteExW
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows_sys::core::{BOOL, PCWSTR};

/// Room for a path, in UTF-16 units: Windows has none that are longer.
const PATH: usize = 32 * 1024;

/// `text` as Windows takes it, with a zero at the end.
fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// The text in `buffer`, up to its first zero.
fn narrow(buffer: &[u16]) -> OsString {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    OsString::from_wide(buffer.get(..end).unwrap_or_default())
}

/// `true` or the last error.
fn check(result: BOOL) -> Result<()> {
    if result == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The size of `buffer` as Windows takes it.
fn size_of_buffer<T>(buffer: &[T]) -> u32 {
    u32::try_from(buffer.len()).unwrap_or(u32::MAX)
}

/// Asks `file` the question `code`; the answer has at most `room` bytes.
pub(super) fn ask(
    file: &File,
    code: u32,
    question: &[u8],
    room: usize
) -> Result<Vec<u8>> {
    let mut answer = vec![0_u8; room];
    let mut filled = 0;
    // SAFETY: the handle is open, both buffers are as long as said, and
    // without an OVERLAPPED the call is over when it returns.
    check(unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            question.as_ptr().cast(),
            size_of_buffer(question),
            answer.as_mut_ptr().cast(),
            size_of_buffer(&answer),
            &raw mut filled,
            null_mut()
        )
    })?;
    answer.truncate(usize::try_from(filled).unwrap_or(0));
    Ok(answer)
}

/// What the device `name` is; all their names without one.
pub(super) fn dos_devices(name: Option<&str>) -> Result<Vec<String>> {
    let name = name.map(wide);
    let name = name.as_ref().map_or(null(), Vec::as_ptr);
    let mut room = PATH;
    loop {
        let mut buffer = vec![0_u16; room];
        // SAFETY: the name is null or ends with a zero, and the buffer is as
        // long as said.
        let filled = unsafe {
            QueryDosDeviceW(name, buffer.as_mut_ptr(), size_of_buffer(&buffer))
        };
        if filled == 0 {
            let error = Error::last_os_error();
            let small = i32::try_from(ERROR_INSUFFICIENT_BUFFER).ok();
            if error.raw_os_error() == small && room < 1 << 24 {
                room *= 4;
                continue;
            }
            return Err(error);
        }
        buffer.truncate(usize::try_from(filled).unwrap_or(0));
        return Ok(buffer
            .split(|c| *c == 0)
            .filter(|name| !name.is_empty())
            .map(String::from_utf16_lossy)
            .collect());
    }
}

/// The names of all volumes, with a backslash at their end.
pub(super) fn volume_names() -> Result<Vec<String>> {
    let mut buffer = [0_u16; 260];
    let room = size_of_buffer(&buffer);
    // SAFETY: the buffer is as long as said.
    let search = unsafe { FindFirstVolumeW(buffer.as_mut_ptr(), room) };
    if search == INVALID_HANDLE_VALUE {
        return Err(Error::last_os_error());
    }
    let mut names = Vec::new();
    let result = loop {
        names.push(narrow(&buffer).to_string_lossy().into_owned());
        // SAFETY: the search is open, and the buffer is as long as said.
        let more =
            unsafe { FindNextVolumeW(search, buffer.as_mut_ptr(), room) };
        if let Err(error) = check(more) {
            let end = i32::try_from(ERROR_NO_MORE_FILES).ok();
            break if error.raw_os_error() == end {
                Ok(names)
            } else {
                Err(error)
            };
        }
    };
    // SAFETY: the search is open, and not used after this.
    unsafe { FindVolumeClose(search) };
    result
}

/// The label and the filesystem of the volume `name`, which ends with a
/// backslash.
pub(super) fn volume_label(name: &str) -> Result<(String, String)> {
    let name = wide(name);
    let (mut label, mut kind) = ([0_u16; 261], [0_u16; 261]);
    // SAFETY: the name ends with a zero, the buffers are as long as said, and
    // what is null is not wanted.
    check(unsafe {
        GetVolumeInformationW(
            name.as_ptr(),
            label.as_mut_ptr(),
            size_of_buffer(&label),
            null_mut(),
            null_mut(),
            null_mut(),
            kind.as_mut_ptr(),
            size_of_buffer(&kind)
        )
    })?;
    let text = |buffer: &[u16]| narrow(buffer).to_string_lossy().into_owned();
    Ok((text(&label), text(&kind)))
}

/// Where the volume with the file `path` is mounted, such as `C:\`.
pub(super) fn mount_point(path: &Path) -> Result<OsString> {
    let path = wide(path);
    let mut buffer = vec![0_u16; PATH];
    // SAFETY: the path ends with a zero, and the buffer is as long as said.
    check(unsafe {
        GetVolumePathNameW(
            path.as_ptr(),
            buffer.as_mut_ptr(),
            size_of_buffer(&buffer)
        )
    })?;
    Ok(narrow(&buffer))
}

/// Whether what is mounted at `place` is on the network.
pub(super) fn is_remote(place: &OsStr) -> bool {
    let place = wide(place);
    // SAFETY: the path ends with a zero.
    unsafe { GetDriveTypeW(place.as_ptr()) == DRIVE_REMOTE }
}

/// The name of the volume that is mounted at `place`.
pub(super) fn volume_at(place: &OsStr) -> Result<String> {
    let place = wide(place);
    let mut buffer = [0_u16; 260];
    // SAFETY: the path ends with a zero, and the buffer is as long as said.
    check(unsafe {
        GetVolumeNameForVolumeMountPointW(
            place.as_ptr(),
            buffer.as_mut_ptr(),
            size_of_buffer(&buffer)
        )
    })?;
    Ok(narrow(&buffer).to_string_lossy().into_owned())
}

/// A folder that `ask` writes into a buffer of the given length.
fn folder(
    ask: unsafe extern "system" fn(*mut u16, u32) -> u32
) -> Result<PathBuf> {
    let mut buffer = vec![0_u16; PATH];
    // SAFETY: only given functions that write no more than they are told to.
    let filled = unsafe { ask(buffer.as_mut_ptr(), size_of_buffer(&buffer)) };
    if filled == 0 || filled >= size_of_buffer(&buffer) {
        return Err(Error::last_os_error());
    }
    Ok(narrow(&buffer).into())
}

/// The folder of Windows itself, `C:\Windows`.
pub(super) fn windows_folder() -> Result<PathBuf> {
    folder(GetSystemWindowsDirectoryW)
}

/// The folder of its programs, `C:\Windows\System32`.
pub(super) fn system_folder() -> Result<PathBuf> {
    folder(GetSystemDirectoryW)
}

/// Adds the name of a page file to the list at `list`.
unsafe extern "system" fn add_page_file(
    list: *mut c_void,
    _: *mut ENUM_PAGE_FILE_INFORMATION,
    name: PCWSTR
) -> BOOL {
    let mut text = Vec::new();
    if !name.is_null() {
        let mut at = name;
        // SAFETY: Windows gives a text with a zero at its end, and this stops
        // there.
        while let unit @ 1.. = unsafe { *at } {
            text.push(unit);
            // SAFETY: as above, there is at least the zero after it.
            at = unsafe { at.add(1) };
        }
    }
    // SAFETY: `page_files` gives its own list, which nothing else uses until
    // that is done.
    unsafe { &mut *list.cast::<Vec<String>>() }
        .push(String::from_utf16_lossy(&text));
    1
}

/// The names of the page files. [`super::facts::page_file`] knows what they
/// mean.
pub(super) fn page_files() -> Result<Vec<String>> {
    let mut files = Vec::<String>::new();
    // SAFETY: the function fits the list it is given, which outlives the
    // call.
    check(unsafe {
        K32EnumPageFilesW(Some(add_page_file), (&raw mut files).cast())
    })?;
    Ok(files)
}

/// The device this computer starts from.
pub(super) fn system_partition() -> Result<String> {
    let mut buffer = [0_u16; 1024];
    let mut size = u32::try_from(size_of_val(&buffer)).unwrap_or(0);
    let (key, value) = (wide(r"SYSTEM\Setup"), wide("SystemPartition"));
    // SAFETY: the names end with a zero, and the buffer has `size` bytes.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &raw mut size
        )
    };
    if result != 0 {
        return Err(Error::from_raw_os_error(result.cast_signed()));
    }
    Ok(narrow(&buffer).to_string_lossy().into_owned())
}

/// Whether this process may write drives.
pub(super) fn is_administrator() -> bool {
    // SAFETY: it takes nothing.
    unsafe { IsUserAnAdmin() != 0 }
}

/// Lets this process load libraries only from Windows' own folder, and not
/// from where the program was saved.
pub(super) fn only_system_libraries() -> Result<()> {
    // SAFETY: it takes a number.
    check(unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) })
}

/// Keeps the computer awake until it is dropped, which has to be in the
/// thread that made it.
pub(super) struct Awake;

impl Awake {
    /// Keeps it awake from now on.
    pub(super) fn new() -> Option<Self> {
        // SAFETY: it takes a number.
        let before = unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)
        };
        (before != 0).then_some(Self)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: it takes a number.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// Another process.
pub(super) struct Process(OwnedHandle);

impl Process {
    /// Starts `program` with `arguments` as an administrator, for which
    /// Windows asks.
    pub(super) fn start_elevated(
        program: &Path,
        arguments: &str
    ) -> Result<Self> {
        let (verb, program) = (wide("runas"), wide(program));
        let arguments = wide(arguments);
        // Extensions of the shell may need it. One that is there already, of
        // another kind, does as well.
        // SAFETY: undone below, in this thread, if it did something.
        let com = unsafe {
            CoInitializeEx(null(), COINIT_APARTMENTTHREADED.cast_unsigned())
        };
        let mut about = SHELLEXECUTEINFOW {
            cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: verb.as_ptr(),
            lpFile: program.as_ptr(),
            lpParameters: arguments.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        // SAFETY: the structure has its size, and its texts end with zeros
        // and outlive the call.
        let result = check(unsafe { ShellExecuteExW(&raw mut about) });
        if com >= 0 {
            // SAFETY: it was initialized above, in this thread.
            unsafe { CoUninitialize() };
        }
        result?;
        if about.hProcess.is_null() {
            return Err(Error::other("no process was started"));
        }
        // SAFETY: the handle is ours, as the mask above says.
        Ok(Self(unsafe {
            OwnedHandle::from_raw_handle(about.hProcess)
        }))
    }

    /// Its number, which no other process gets as long as this lives.
    pub(super) fn id(&self) -> u32 {
        // SAFETY: the handle is open.
        unsafe { GetProcessId(self.0.as_raw_handle()) }
    }

    /// Whether it still runs.
    pub(super) fn is_running(&self) -> bool {
        // SAFETY: the handle is open.
        unsafe {
            WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_TIMEOUT
        }
    }
}

/// Makes the pipe `name`, for one other process of this user or of an
/// administrator of this computer.
pub(super) fn make_pipe(name: &str) -> Result<File> {
    let name = wide(name);
    let rights = wide("D:P(A;;GA;;;OW)(A;;GA;;;BA)");
    let mut descriptor = null_mut();
    // SAFETY: the text ends with a zero, and there is room for the pointer.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            null_mut()
        )
    })?;
    let security = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0
    };
    // SAFETY: the name ends with a zero, and the descriptor is valid until it
    // is freed below.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            // Both ways, which `is_connected` needs for its last step, and
            // not one that somebody else made before.
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            // It does not wait until the other side is known.
            PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT,
            1,
            64 * 1024,
            64 * 1024,
            0,
            &raw const security
        )
    };
    let error = Error::last_os_error();
    // SAFETY: it was allocated by the function above, and is not used any
    // more.
    unsafe { LocalFree(descriptor) };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(error);
    }
    // SAFETY: the handle was made just now, and nothing else has it.
    Ok(unsafe { File::from_raw_handle(pipe) })
}

/// Whether another process has opened `pipe`, which [`make_pipe`] made. From
/// then on, reading and writing wait for it.
pub(super) fn is_connected(pipe: &File) -> Result<bool> {
    // SAFETY: the handle is open, and the pipe does not wait.
    let result = unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) };
    if let Err(error) = check(result) {
        let code = error.raw_os_error().map(i32::cast_unsigned);
        if code == Some(ERROR_PIPE_LISTENING) {
            return Ok(false);
        }
        if code != Some(ERROR_PIPE_CONNECTED) {
            return Err(error);
        }
    } else {
        // That only says that the pipe can be opened now.
        return Ok(false);
    }
    let mode = PIPE_WAIT;
    // SAFETY: the handle is open, and the number outlives the call.
    check(unsafe {
        SetNamedPipeHandleState(
            pipe.as_raw_handle(),
            &raw const mode,
            null(),
            null()
        )
    })?;
    Ok(true)
}

/// The process that opened `pipe`, or with `server` the one that made it.
pub(super) fn other_side(pipe: &File, server: bool) -> Result<u32> {
    let mut id = 0;
    let pipe = pipe.as_raw_handle();
    // SAFETY: the handle is open, and there is room for the number.
    check(unsafe {
        if server {
            GetNamedPipeServerProcessId(pipe, &raw mut id)
        } else {
            GetNamedPipeClientProcessId(pipe, &raw mut id)
        }
    })?;
    if id == 0 {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(id)
}

/// The kind of images that [`make_vhd`] makes.
#[cfg(test)]
const VHD: windows_sys::Win32::Storage::Vhd::VIRTUAL_STORAGE_TYPE = {
    use windows_sys::Win32::Storage::Vhd as vhd;
    vhd::VIRTUAL_STORAGE_TYPE {
        DeviceId: vhd::VIRTUAL_STORAGE_TYPE_DEVICE_VHD,
        VendorId: vhd::VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT
    }
};

/// The error `code`, if it is one.
#[cfg(test)]
fn succeeded(code: u32) -> Result<()> {
    if code == 0 {
        return Ok(());
    }
    Err(Error::from_raw_os_error(code.cast_signed()))
}

/// Makes the image `file` of a disk of `size` bytes, with room for all of it.
#[cfg(test)]
pub(super) fn make_vhd(file: &Path, size: u64) -> Result<()> {
    use windows_sys::Win32::Storage::Vhd as vhd;
    let file = wide(file);
    let about = vhd::CREATE_VIRTUAL_DISK_PARAMETERS {
        Version: vhd::CREATE_VIRTUAL_DISK_VERSION_1,
        Anonymous: vhd::CREATE_VIRTUAL_DISK_PARAMETERS_0 {
            Version1: vhd::CREATE_VIRTUAL_DISK_PARAMETERS_0_0 {
                MaximumSize: size,
                SectorSizeInBytes: 512,
                ..Default::default()
            }
        }
    };
    let mut handle = null_mut();
    // SAFETY: the name ends with a zero, the parameters are of the version
    // they say, and there is room for the handle.
    succeeded(unsafe {
        vhd::CreateVirtualDisk(
            &VHD,
            file.as_ptr(),
            vhd::VIRTUAL_DISK_ACCESS_ALL,
            null_mut(),
            vhd::CREATE_VIRTUAL_DISK_FLAG_FULL_PHYSICAL_ALLOCATION,
            0,
            &raw const about,
            null(),
            &raw mut handle
        )
    })?;
    // SAFETY: the handle was made just now, and nothing else has it.
    drop(unsafe { OwnedHandle::from_raw_handle(handle) });
    Ok(())
}

/// An image that is attached as a disk until this is dropped.
#[cfg(test)]
pub(super) struct Attached(OwnedHandle);

#[cfg(test)]
impl Attached {
    /// Attaches the image `file`.
    pub(super) fn new(file: &Path) -> Result<Self> {
        use windows_sys::Win32::Storage::Vhd as vhd;
        let file = wide(file);
        let mut handle = null_mut();
        // SAFETY: the name ends with a zero, and there is room for the
        // handle.
        succeeded(unsafe {
            vhd::OpenVirtualDisk(
                &VHD,
                file.as_ptr(),
                vhd::VIRTUAL_DISK_ACCESS_ALL,
                vhd::OPEN_VIRTUAL_DISK_FLAG_NONE,
                null(),
                &raw mut handle
            )
        })?;
        // SAFETY: the handle was made just now, and nothing else has it.
        let disk = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        // SAFETY: the handle is open, and nothing else is passed.
        succeeded(unsafe {
            vhd::AttachVirtualDisk(
                disk.0.as_raw_handle(),
                null_mut(),
                vhd::ATTACH_VIRTUAL_DISK_FLAG_NONE,
                0,
                null(),
                null()
            )
        })?;
        Ok(disk)
    }
}

#[cfg(test)]
impl Drop for Attached {
    fn drop(&mut self) {
        use windows_sys::Win32::Storage::Vhd as vhd;
        // It can be detached already, as it was ejected.
        // SAFETY: the handle is open.
        let result = succeeded(unsafe {
            vhd::DetachVirtualDisk(
                self.0.as_raw_handle(),
                vhd::DETACH_VIRTUAL_DISK_FLAG_NONE,
                0
            )
        });
        println!("detaching the disk: {result:?}");
    }
}

/// An account without special rights, on a computer that is thrown away.
#[cfg(test)]
pub(super) struct User(OwnedHandle);

#[cfg(test)]
impl User {
    /// What it is called.
    pub(super) const NAME: &str = "zoi-media-test";

    /// Makes it, with a password that nobody knows.
    pub(super) fn new() -> Self {
        use std::hash::{BuildHasher as _, RandomState};

        use windows_sys::Win32::Security::{
            LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, LogonUserW
        };
        // Longer ones make `net` ask a question.
        let secret = RandomState::new().hash_one(0) >> 32;
        let secret = format!("Zoi-{secret:08x}");
        let made = std::process::Command::new("net")
            .args(["user", Self::NAME, &secret, "/add"])
            .output()
            .expect("it runs");
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        let (name, here) = (wide(Self::NAME), wide("."));
        let secret = wide(&secret);
        let mut handle = null_mut();
        // SAFETY: the texts end with zeros, and there is room for the handle.
        check(unsafe {
            LogonUserW(
                name.as_ptr(),
                here.as_ptr(),
                secret.as_ptr(),
                LOGON32_LOGON_INTERACTIVE,
                LOGON32_PROVIDER_DEFAULT,
                &raw mut handle
            )
        })
        .expect("the account can be used");
        // SAFETY: the handle was made just now, and nothing else has it.
        Self(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// Does `what` in this thread, with the rights of the account.
    pub(super) fn does<T>(&self, what: impl FnOnce() -> T) -> T {
        use windows_sys::Win32::Security::{
            ImpersonateLoggedOnUser, RevertToSelf
        };

        /// Gives the thread its rights back.
        struct Back;

        impl Drop for Back {
            fn drop(&mut self) {
                // SAFETY: it takes nothing.
                unsafe { RevertToSelf() };
            }
        }

        let _back = Back;
        // SAFETY: the handle is open.
        check(unsafe { ImpersonateLoggedOnUser(self.0.as_raw_handle()) })
            .expect("the thread has the rights of the account");
        what()
    }
}

#[cfg(test)]
impl Drop for User {
    fn drop(&mut self) {
        std::process::Command::new("net")
            .args(["user", Self::NAME, "/delete"])
            .output()
            .ok();
    }
}
