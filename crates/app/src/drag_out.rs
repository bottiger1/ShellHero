//! Dragging files out of the window, to Explorer or any other program that takes files.
//!
//! The files are on a server, so nothing is copied before the other program asks for it. It reads
//! them through this one, and shows its own progress and questions about files that exist.

use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    os::windows::ffi::OsStrExt as _,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use shellhero_core::ssh::sftp::{Item, RemotePath, Source};
use tokio::sync::mpsc::UnboundedSender;
use windows::{
    Win32::{
        Foundation::{
            DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC, E_FAIL, E_INVALIDARG, E_NOTIMPL,
            E_POINTER, FILETIME, GlobalFree, OLE_E_ADVISENOTSUPPORTED, S_OK,
        },
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
        System::{
            Com::{
                DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject, IDataObject_Impl, IEnumFORMATETC,
                IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGMEDIUM,
                STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET, TYMED_HGLOBAL,
                TYMED_ISTREAM,
            },
            DataExchange::RegisterClipboardFormatW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize},
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
            Threading::{AttachThreadInput, GetCurrentThreadId},
        },
        UI::{
            Input::KeyboardAndMouse::ReleaseCapture,
            Shell::{
                CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FD_WRITESTIME,
                FILEDESCRIPTORW, IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
            },
            WindowsAndMessaging::{
                DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_NOREMOVE, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage,
            },
        },
    },
    core::{BOOL, HRESULT, Ref, Result, implement},
};

type Read = Box<dyn FnMut(&mut [u8]) -> std::result::Result<usize, String> + Send>;

/// Where the files come from.
trait Origin: Send + Sync {
    fn everything(&self) -> std::result::Result<(Vec<Item>, usize), String>;
    /// Fills what it is given, except at the end of the file.
    fn read(&self, from: &RemotePath, at: u64) -> Read;
}

struct Remote {
    source: Source,
    from: Vec<RemotePath>,
}

impl Origin for Remote {
    fn everything(&self) -> std::result::Result<(Vec<Item>, usize), String> {
        self.source.everything(&self.from)
    }

    fn read(&self, from: &RemotePath, at: u64) -> Read {
        let mut reader = self.source.read(from.clone(), at);
        Box::new(move |to| reader.read(to))
    }
}

/// Lets the user drop these somewhere. For the window's thread, while the left button is down.
/// Returns whether files are being copied, for as long as anyone wants to know. What goes wrong
/// is sent to `tell`.
pub fn start(source: Source, from: Vec<RemotePath>, tell: UnboundedSender<String>) -> Arc<AtomicBool> {
    let copying = Arc::new(AtomicBool::new(false));
    // SAFETY: neither has any requirements. The window may not hold the mouse, which is fine.
    let window_thread = unsafe {
        let _ = ReleaseCapture();
        GetCurrentThreadId()
    };
    let shared = copying.clone();
    // Other programs wait for this thread while files are read, which the window must not do.
    let started = std::thread::Builder::new().name("drag".into()).spawn(move || {
        drag(Arc::new(Remote { source, from }), window_thread, tell, &shared);
        shared.store(false, Ordering::Relaxed);
    });
    if let Err(e) = started {
        log::error!("cannot start a drag: {e}");
    }
    copying
}

fn drag(origin: Arc<dyn Origin>, window_thread: u32, tell: UnboundedSender<String>, copying: &Arc<AtomicBool>) {
    // SAFETY: OLE is started and ended on this thread, and everything made from it is gone before.
    unsafe {
        if OleInitialize(None).is_err() {
            return;
        }
        let life = Arc::new(());
        {
            let data: IDataObject = Data::new(origin, tell, copying.clone(), life.clone()).into();
            let me = GetCurrentThreadId();
            // Gives this thread the message queue that the next call needs.
            let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
            // The mouse button went down in the window, so its thread knows about the mouse.
            let _ = AttachThreadInput(me, window_thread, true);
            let mouse: IDropSource = Mouse { me, window_thread }.into();
            let mut effect = DROPEFFECT_NONE;
            let _ = DoDragDrop(&data, &mouse, DROPEFFECT_COPY, &mut effect);
            let _ = AttachThreadInput(me, window_thread, false);
        }
        serve(&life);
        OleUninitialize();
    }
}

/// Explorer goes on copying after the drop. Its requests arrive as messages, until it lets go.
fn serve(life: &Arc<()>) {
    while Arc::strong_count(life) > 1 {
        // SAFETY: the message lives until it was handled.
        unsafe {
            MsgWaitForMultipleObjects(None, false, 500, QS_ALLINPUT);
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

#[implement(IDropSource)]
struct Mouse {
    me: u32,
    window_thread: u32,
}

impl IDropSource_Impl for Mouse_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let end = if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            return S_OK;
        };
        // The other program may now read whole files, and the window must not wait for that.
        // SAFETY: no requirements.
        let _ = unsafe { AttachThreadInput(self.me, self.window_thread, false) };
        end
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct Data {
    origin: Arc<dyn Origin>,
    /// Looked up when they are first asked for, which is after the drop.
    items: OnceLock<Option<Vec<Item>>>,
    tell: UnboundedSender<String>,
    copying: Arc<AtomicBool>,
    /// Whether the other program may copy in the background.
    background: AtomicBool,
    list: u16,
    contents: u16,
    /// Tells when nobody uses this any more.
    life: Arc<()>,
}

/// The number of a format that has a name.
fn format(name: windows::core::PCWSTR) -> u16 {
    // SAFETY: the names are constants.
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

impl Data {
    fn new(origin: Arc<dyn Origin>, tell: UnboundedSender<String>, copying: Arc<AtomicBool>, life: Arc<()>) -> Self {
        Self {
            origin,
            items: OnceLock::new(),
            tell,
            copying,
            background: AtomicBool::new(true),
            list: format(CFSTR_FILEDESCRIPTORW),
            contents: format(CFSTR_FILECONTENTS),
            life,
        }
    }

    fn formats(&self) -> [FORMATETC; 2] {
        [(self.list, TYMED_HGLOBAL), (self.contents, TYMED_ISTREAM)].map(|(format, tymed)| FORMATETC {
            cfFormat: format,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: tymed.0 as u32,
        })
    }

    fn supports(&self, wanted: &FORMATETC) -> bool {
        self.formats().iter().any(|f| f.cfFormat == wanted.cfFormat && f.tymed & wanted.tymed != 0)
    }

    fn items(&self) -> Result<&[Item]> {
        let find = || match self.origin.everything() {
            Ok((items, left_out)) => {
                if let Some(long) = items.iter().find(|i| i.to.as_os_str().encode_wide().count() >= 260) {
                    let _ = self.tell.send(format!("{}: The path is too long. Use Download instead.", long.to.display()));
                    return None;
                }
                if left_out > 0 {
                    let what = if left_out == 1 { "1 link or device was".into() } else { format!("{left_out} links and devices were") };
                    let _ = self.tell.send(format!("{what} left out."));
                }
                Some(items)
            }
            Err(why) => {
                let _ = self.tell.send(why);
                None
            }
        };
        self.items.get_or_init(find).as_deref().ok_or(E_FAIL.into())
    }

    /// The list of files, as a number followed by one description each.
    fn describe(items: &[Item]) -> Vec<u8> {
        let mut list = (items.len() as u32).to_ne_bytes().to_vec();
        for item in items {
            let flags = FD_UNICODE.0 | FD_ATTRIBUTES.0 | FD_PROGRESSUI.0;
            let mut d = FILEDESCRIPTORW { dwFlags: flags as u32, ..Default::default() };
            if item.from.is_some() {
                d.dwFlags |= FD_FILESIZE.0 as u32;
                d.dwFileAttributes = FILE_ATTRIBUTE_NORMAL.0;
                (d.nFileSizeHigh, d.nFileSizeLow) = ((item.size >> 32) as u32, item.size as u32);
            } else {
                d.dwFileAttributes = FILE_ATTRIBUTE_DIRECTORY.0;
            }
            if let Some(seconds) = item.modified {
                d.dwFlags |= FD_WRITESTIME.0 as u32;
                // Windows counts tenths of microseconds since 1601.
                let ticks = (u64::from(seconds) + 11_644_473_600) * 10_000_000;
                d.ftLastWriteTime = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
            }
            let mut name = [0; 260];
            // The last one stays zero.
            for (to, from) in name[..259].iter_mut().zip(item.to.as_os_str().encode_wide()) {
                *to = from;
            }
            d.cFileName = name;
            // SAFETY: the structure is packed, so it has no gaps with undefined content.
            list.extend(unsafe { std::slice::from_raw_parts((&raw const d).cast::<u8>(), size_of::<FILEDESCRIPTORW>()) });
        }
        list
    }
}

fn medium(tymed: i32, u: STGMEDIUM_0) -> STGMEDIUM {
    STGMEDIUM { tymed: tymed as u32, u, pUnkForRelease: ManuallyDrop::new(None) }
}

impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, wanted: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: the caller passes a valid pointer or none.
        let wanted = unsafe { wanted.as_ref() }.ok_or(E_POINTER)?;
        if !self.supports(wanted) {
            return Err(DV_E_FORMATETC.into());
        }
        let items = self.items()?;
        if wanted.cfFormat == self.list {
            let list = Data::describe(items);
            // SAFETY: the memory is as large as the list, and belongs to the caller afterwards.
            unsafe {
                let memory = GlobalAlloc(GMEM_MOVEABLE, list.len())?;
                let to = GlobalLock(memory);
                if to.is_null() {
                    let _ = GlobalFree(Some(memory));
                    return Err(E_FAIL.into());
                }
                std::ptr::copy_nonoverlapping(list.as_ptr(), to.cast(), list.len());
                let _ = GlobalUnlock(memory);
                return Ok(medium(TYMED_HGLOBAL.0, STGMEDIUM_0 { hGlobal: memory }));
            }
        }
        let item = usize::try_from(wanted.lindex).ok().and_then(|i| items.get(i));
        let Some((item, from)) = item.and_then(|i| Some((i, i.from.clone()?))) else { return Err(DV_E_FORMATETC.into()) };
        self.copying.store(true, Ordering::Relaxed);
        let stream: IStream = Stream {
            origin: self.origin.clone(),
            from,
            size: item.size,
            tell: self.tell.clone(),
            place: Mutex::new(Place { at: 0, read: None }),
            _life: self.life.clone(),
        }
        .into();
        Ok(medium(TYMED_ISTREAM.0, STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(stream)) }))
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(DV_E_FORMATETC.into())
    }

    fn QueryGetData(&self, wanted: *const FORMATETC) -> HRESULT {
        // SAFETY: the caller passes a valid pointer or none.
        match unsafe { wanted.as_ref() } {
            Some(wanted) if self.supports(wanted) => S_OK,
            Some(_) => DV_E_FORMATETC,
            None => E_POINTER,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: the caller passes a valid pointer or none.
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        E_NOTIMPL
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // SAFETY: the formats are copied during the call.
        unsafe { SHCreateStdEnumFmtEtc(&self.formats()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for Data_Impl {
    fn SetAsyncMode(&self, on: BOOL) -> Result<()> {
        self.background.store(on.as_bool(), Ordering::Relaxed);
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(self.background.load(Ordering::Relaxed).into())
    }

    fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
        self.copying.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.copying.load(Ordering::Relaxed).into())
    }

    fn EndOperation(&self, _: HRESULT, _: Ref<IBindCtx>, _: u32) -> Result<()> {
        self.copying.store(false, Ordering::Relaxed);
        Ok(())
    }
}

/// One file, read from the server as it is asked for.
#[implement(IStream)]
struct Stream {
    origin: Arc<dyn Origin>,
    from: RemotePath,
    size: u64,
    tell: UnboundedSender<String>,
    place: Mutex<Place>,
    _life: Arc<()>,
}

struct Place {
    at: u64,
    /// Reads on from there. Started when needed.
    read: Option<Read>,
}

impl Stream {
    fn fill(&self, to: &mut [u8]) -> Result<usize> {
        let mut place = self.place.lock().unwrap_or_else(|e| e.into_inner());
        let at = place.at;
        match place.read.get_or_insert_with(|| self.origin.read(&self.from, at))(to) {
            Ok(n) => {
                place.at += n as u64;
                Ok(n)
            }
            Err(why) => {
                // An error, never an early end, or half a file would look complete.
                let _ = self.tell.send(format!("{}: {why}", shellhero_core::ssh::sftp::name_of(&self.from)));
                Err(E_FAIL.into())
            }
        }
    }
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut c_void, len: u32, read: *mut u32) -> HRESULT {
        if to.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller gives this much room, and a place for the number or none.
        unsafe {
            std::ptr::write_bytes(to.cast::<u8>(), 0, len as usize);
            let result = self.fill(std::slice::from_raw_parts_mut(to.cast(), len as usize));
            if let Some(read) = read.as_mut() {
                *read = result.as_ref().map_or(0, |n| *n as u32);
            }
            result.map_or_else(|e| e.code(), |_| S_OK)
        }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        E_NOTIMPL
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let mut place = self.place.lock().unwrap_or_else(|e| e.into_inner());
        let start = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => place.at,
            STREAM_SEEK_END => self.size,
            _ => return Err(E_INVALIDARG.into()),
        };
        let at = start.checked_add_signed(by).ok_or(E_INVALIDARG)?;
        if at != place.at {
            *place = Place { at, read: None };
        }
        // SAFETY: the caller passes a valid pointer or none.
        if let Some(now) = unsafe { now.as_mut() } {
            *now = at;
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn CopyTo(&self, to: Ref<IStream>, most: u64, read: *mut u64, written: *mut u64) -> Result<()> {
        let to = to.ok()?;
        let mut buffer = vec![0; 256 * 1024];
        let mut done = 0;
        while done < most {
            let part = buffer.len().min(usize::try_from(most - done).unwrap_or(usize::MAX));
            let n = self.fill(&mut buffer[..part])?;
            let mut start = 0;
            while start < n {
                let mut wrote = 0;
                // SAFETY: the buffer is this long, and the number lives until the call returns.
                unsafe { to.Write(buffer[start..].as_ptr().cast(), (n - start) as u32, Some(&mut wrote)) }.ok()?;
                if wrote == 0 {
                    return Err(E_FAIL.into());
                }
                start += wrote as usize;
            }
            done += n as u64;
            if n < part {
                break;
            }
        }
        // SAFETY: the caller passes valid pointers or none.
        unsafe {
            if let Some(read) = read.as_mut() {
                *read = done;
            }
            if let Some(written) = written.as_mut() {
                *written = done;
            }
        }
        Ok(())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Stat(&self, to: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        // SAFETY: the caller passes a valid pointer or none.
        let to = unsafe { to.as_mut() }.ok_or(E_POINTER)?;
        *to = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.size, ..Default::default() };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, path::Path, time::{Duration, Instant}};

    use windows::{
        Win32::{
            Foundation::{HWND, POINTL},
            System::Ole::IDropTarget,
            UI::Shell::{IShellFolder, IShellItem, SHCreateItemFromParsingName, BHID_SFObject},
        },
        core::HSTRING,
    };

    use super::*;

    struct Memory(Vec<Item>, HashMap<Vec<u8>, Vec<u8>>);

    impl Origin for Memory {
        fn everything(&self) -> std::result::Result<(Vec<Item>, usize), String> {
            Ok((self.0.clone(), 0))
        }

        fn read(&self, from: &RemotePath, at: u64) -> Read {
            let data = self.1.get(from.as_bytes()).map(|d| d[at as usize..].to_vec());
            let mut at = 0;
            Box::new(move |to| {
                let data = data.as_ref().ok_or("gone")?;
                let n = to.len().min(data.len() - at);
                to[..n].copy_from_slice(&data[at..at + n]);
                at += n;
                Ok(n)
            })
        }
    }

    /// Drops files on a folder the way the mouse would, and lets Windows copy them.
    fn drop_on(folder: &Path, origin: Memory, done: impl Fn() -> bool) -> Vec<String> {
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let life = Arc::new(());
        unsafe {
            OleInitialize(None).unwrap();
            {
                let data: IDataObject = Data::new(Arc::new(origin), tell, Arc::default(), life.clone()).into();
                let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder), None).unwrap();
                let shell: IShellFolder = item.BindToHandler(None, &BHID_SFObject).unwrap();
                let target: IDropTarget = shell.CreateViewObject(HWND::default()).unwrap();
                let (at, mut effect) = (POINTL::default(), DROPEFFECT_COPY);
                target.DragEnter(&data, MK_LBUTTON, at, &mut effect).unwrap();
                assert_eq!(effect, DROPEFFECT_COPY, "Windows does not take it");
                let _ = target.DragOver(MK_LBUTTON, at, &mut effect);
                target.Drop(&data, MODIFIERKEYS_FLAGS(0), at, &mut effect).unwrap();
            }
            let start = Instant::now();
            while !(done() && Arc::strong_count(&life) == 1) && start.elapsed() < Duration::from_secs(20) {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(Arc::strong_count(&life), 1, "something was not let go");
            OleUninitialize();
        }
        std::iter::from_fn(|| told.try_recv().ok()).collect()
    }

    #[test]
    fn windows_copies_what_is_dropped() {
        let here = tempfile::tempdir().unwrap();
        let big: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        let file = |to: &str, from: &str, size| Item { to: to.into(), from: Some(from.into()), size, modified: Some(1_600_000_000) };
        let folder = |to: &str| Item { to: to.into(), from: None, size: 0, modified: None };
        let items =
            vec![folder("d"), folder("d\\empty"), file("d\\ü big.bin", "/d/big", 3_000_000), file("small.txt", "/small", 5), file("none", "/none", 0)];
        let data = HashMap::from([(b"/d/big".to_vec(), big.clone()), (b"/small".to_vec(), b"small".to_vec()), (b"/none".to_vec(), vec![])]);
        let path = here.path().to_owned();
        let told = drop_on(here.path(), Memory(items, data), || path.join("none").exists());
        assert_eq!(told, [""; 0]);
        assert!(std::fs::read(path.join("d/ü big.bin")).unwrap() == big);
        assert_eq!(std::fs::read(path.join("small.txt")).unwrap(), b"small");
        assert!(path.join("d/empty").is_dir());
        let modified = std::fs::metadata(path.join("small.txt")).unwrap().modified().unwrap();
        assert_eq!(modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_600_000_000);
    }

    #[test]
    fn streams_report_errors_and_seek() {
        let data = HashMap::from([(b"/a".to_vec(), b"0123456789".to_vec())]);
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let origin: Arc<dyn Origin> = Arc::new(Memory(Vec::new(), data));
        let stream = |from: &str| -> IStream {
            let place = Mutex::new(Place { at: 0, read: None });
            Stream { origin: origin.clone(), from: from.into(), size: 10, tell: tell.clone(), place, _life: Arc::default() }.into()
        };
        let read = |s: &IStream| {
            let (mut to, mut n) = ([0; 4], 0);
            unsafe { s.Read(to.as_mut_ptr().cast(), 4, Some(&mut n)) }.ok().map(|()| to[..n as usize].to_vec())
        };
        let good = stream("/a");
        assert_eq!(read(&good).unwrap(), b"0123");
        unsafe { good.Seek(-3, STREAM_SEEK_END, None) }.unwrap();
        assert_eq!((read(&good).unwrap(), read(&good).unwrap()), (b"789".to_vec(), vec![]));
        assert!(read(&stream("/missing")).is_err());
        assert_eq!(told.try_recv().unwrap(), "missing: gone");
    }
}
