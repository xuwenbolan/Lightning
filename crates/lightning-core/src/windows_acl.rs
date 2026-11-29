//! Windows: an owner-only DACL on the data directory.
//!
//! The data directory sits under `%APPDATA%` and used to inherit the profile's ACL: the user,
//! SYSTEM and the Administrators group. It holds the node's secret key, the bridge's TLS and
//! phone keys, the OpenList password, clipboard history and share links, so it gets its own
//! *protected* DACL (nothing inherited from above) with exactly two entries:
//!
//! - the user running the app (the SID from the process token), full control;
//! - SYSTEM, full control: Windows itself, Defender and other antivirus scanners, Windows
//!   Search and backup services run as SYSTEM and keep working.
//!
//! Both entries are inheritable by files and folders (OI|CI), so everything created in the
//! directory later (the database and its -wal / -shm, node.key, config.toml, logs, the blob
//! store, the TLS folder, temp files) gets them without any per-file code. Setting the DACL
//! also replaces the inherited entries of what is already in the directory (Windows
//! propagates them), which repairs installs of 0.1.0 in one call.
//!
//! Administrators are left out on purpose. An elevated administrator can still take
//! ownership, and backup software that reads with the backup privilege bypasses the DACL
//! anyway; what the entry would add is that any elevated process of any administrator
//! account reads the keys without doing either. A backup or sync tool that runs as another
//! account without the backup privilege can no longer copy the folder, which is intended:
//! the node key identifies this machine and must not be restored on another one.
//!
//! Everything here is best effort for the caller: on a file system without ACLs (FAT32,
//! exFAT, some network shares) the calls fail and the app runs on with what it has.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AddAccessAllowedAceEx, CopySid, CreateWellKnownSid, EqualSid, GetAce, GetLengthSid,
    GetSecurityDescriptorControl, GetTokenInformation, InitializeAcl, TokenUser, WinLocalSystemSid,
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION, CONTAINER_INHERIT_ACE,
    DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    UNPROTECTED_DACL_SECURITY_INFORMATION, WELL_KNOWN_SID_TYPE,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `ACCESS_ALLOWED_ACE_TYPE` (winnt.h); windows-sys keeps it behind a feature of its own.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
/// The flags of both entries on the directory itself.
const INHERIT_TO_CHILDREN: u8 = (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) as u8;

/// Left in the directory once its DACL has been set *and* pushed to everything in it.
///
/// `SetNamedSecurityInfoW` sets the directory's own DACL first and then rewrites the
/// inherited entries of everything below it. When that walk fails part way (a file in use,
/// a long path), the directory already looks right while some of its contents still carry
/// the profile's inherited entries (Administrators). Without this mark a later start would
/// see the right root and never push again.
pub(crate) const PUSHED_MARK: &str = "acl-pushed";

/// Give `dir` the owner-only DACL and push it to everything in it, unless that was done
/// completely before. `Ok(true)` when it was (re)written.
pub(crate) fn secure_dir(dir: &Path) -> io::Result<bool> {
    let who = Identities::current()?;
    let mark = dir.join(PUSHED_MARK);
    if mark.is_file() && read_dacl(dir, &who)?.is_owner_only_root() {
        return Ok(false);
    }
    // Whatever happens below, the mark only stands for a push that went through.
    let _ = std::fs::remove_file(&mark);
    let acl = owner_only_acl(&who)?;
    // Also when the root is right already: setting the DACL again is what makes Windows
    // walk the tree and reset what the children inherit.
    set_dacl(dir, acl.as_ptr(), PROTECTED_DACL_SECURITY_INFORMATION)?;
    // Not written: the next start pushes again, which is all that is lost.
    let _ = std::fs::write(&mark, b"");
    Ok(true)
}

/// Something inside the data directory that grants access to anyone but the user and
/// SYSTEM (a file moved in from elsewhere keeps its own ACL; a tool may have added an entry)
/// goes back to inheriting the directory's DACL alone. `Ok(true)` when it was rewritten.
pub(crate) fn repair_child(path: &Path) -> io::Result<bool> {
    let who = Identities::current()?;
    if read_dacl(path, &who)?.only_user_and_system() {
        return Ok(false);
    }
    // An empty, unprotected DACL: no entries of its own, everything from the parent.
    let empty = empty_acl()?;
    set_dacl(path, empty.as_ptr(), UNPROTECTED_DACL_SECURITY_INFORMATION)?;
    Ok(true)
}

/// Whose an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    User,
    System,
    Other,
}

/// One entry of a DACL, as far as the checks here care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ace {
    pub(crate) kind: u8,
    pub(crate) flags: u8,
    pub(crate) mask: u32,
    pub(crate) who: Who,
}

impl Ace {
    pub(crate) fn is_allow(&self) -> bool {
        self.kind == ACCESS_ALLOWED_ACE_TYPE
    }

    #[cfg(test)]
    pub(crate) fn is_inherited(&self) -> bool {
        self.flags & windows_sys::Win32::Security::INHERITED_ACE as u8 != 0
    }
}

/// A file's or folder's DACL.
#[derive(Debug)]
pub(crate) struct Dacl {
    /// Does not inherit from its parent.
    pub(crate) protected: bool,
    /// `None` is a null DACL: everyone has full access.
    pub(crate) aces: Option<Vec<Ace>>,
}

impl Dacl {
    /// Exactly what [`secure_dir`] writes.
    fn is_owner_only_root(&self) -> bool {
        let Some(aces) = &self.aces else {
            return false;
        };
        let full = |who| Ace {
            kind: ACCESS_ALLOWED_ACE_TYPE,
            flags: INHERIT_TO_CHILDREN,
            mask: FILE_ALL_ACCESS,
            who,
        };
        self.protected
            && aces.len() == 2
            && aces.contains(&full(Who::User))
            && aces.contains(&full(Who::System))
    }

    /// Only the user and SYSTEM are granted anything (inherited or not).
    pub(crate) fn only_user_and_system(&self) -> bool {
        self.aces
            .as_ref()
            .is_some_and(|aces| aces.iter().all(|a| a.is_allow() && a.who != Who::Other))
    }
}

/// Read the DACL of `path`, telling the user's and SYSTEM's entries from everyone else's.
#[cfg(test)]
pub(crate) fn read_dacl_of(path: &Path) -> io::Result<Dacl> {
    read_dacl(path, &Identities::current()?)
}

fn read_dacl(path: &Path, who: &Identities) -> io::Result<Dacl> {
    let wide = wide(path);
    let mut dacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the out pointers are valid. On
    // success `descriptor` is a LocalAlloc'd block (freed by `Local`) and `dacl` points into it.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let descriptor = Local(descriptor);

    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: `descriptor` is the valid descriptor returned above.
    if unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let protected = control & SE_DACL_PROTECTED != 0;
    if dacl.is_null() {
        return Ok(Dacl {
            protected,
            aces: None,
        });
    }

    // SAFETY: `dacl` is non-null and points into `descriptor`, which is alive.
    let count = unsafe { (*dacl).AceCount };
    let mut aces = Vec::with_capacity(count.into());
    for index in 0..u32::from(count) {
        let mut ace: *mut c_void = null_mut();
        // SAFETY: `index` is below the ACL's entry count; `ace` is a valid out pointer.
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every entry starts with an ACE_HEADER. Only for an access-allowed entry is
        // the rest read as ACCESS_ALLOWED_ACE, whose SID starts at `SidStart` and is
        // `AceSize` bounded (checked by the system when the ACL was stored).
        let entry = unsafe {
            let header = *(ace as *const ACE_HEADER);
            if header.AceType == ACCESS_ALLOWED_ACE_TYPE {
                let allowed = ace as *const ACCESS_ALLOWED_ACE;
                let sid = std::ptr::addr_of!((*allowed).SidStart) as PSID;
                Ace {
                    kind: header.AceType,
                    flags: header.AceFlags,
                    mask: (*allowed).Mask,
                    who: who.classify(sid),
                }
            } else {
                Ace {
                    kind: header.AceType,
                    flags: header.AceFlags,
                    mask: 0,
                    who: Who::Other,
                }
            }
        };
        aces.push(entry);
    }
    Ok(Dacl {
        protected,
        aces: Some(aces),
    })
}

fn set_dacl(path: &Path, acl: *const ACL, protection: u32) -> io::Result<()> {
    let wide = wide(path);
    // SAFETY: `wide` is NUL-terminated, `acl` is a valid ACL that outlives the call; owner,
    // group and SACL are not being set, so their pointers may be null.
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | protection,
            null_mut(),
            null_mut(),
            acl,
            null(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// The user's and SYSTEM's full control, both inherited by files and folders.
fn owner_only_acl(who: &Identities) -> io::Result<AclBuf> {
    let mut acl = AclBuf::new(&[&who.user, &who.system])?;
    for sid in [&who.user, &who.system] {
        acl.allow(sid, INHERIT_TO_CHILDREN.into(), FILE_ALL_ACCESS)?;
    }
    Ok(acl)
}

fn empty_acl() -> io::Result<AclBuf> {
    AclBuf::new(&[])
}

/// An ACL being built, in DWORD-aligned memory as the API requires.
pub(crate) struct AclBuf(Vec<u32>);

impl AclBuf {
    /// Room for one access-allowed entry per SID in `sids`.
    pub(crate) fn new(sids: &[&Sid]) -> io::Result<Self> {
        let entry = std::mem::size_of::<ACCESS_ALLOWED_ACE>() - std::mem::size_of::<u32>();
        let bytes =
            std::mem::size_of::<ACL>() + sids.iter().map(|s| entry + s.len()).sum::<usize>();
        let mut buf = vec![0u32; bytes.div_ceil(4)];
        let len = u32::try_from(buf.len() * 4).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: `buf` is `len` bytes of DWORD-aligned memory owned by this value.
        if unsafe { InitializeAcl(buf.as_mut_ptr().cast(), len, ACL_REVISION) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buf))
    }

    pub(crate) fn allow(&mut self, sid: &Sid, flags: u32, mask: u32) -> io::Result<()> {
        // SAFETY: the buffer holds an initialized ACL sized for this entry (see `new`); the
        // SID is valid and only read.
        if unsafe {
            AddAccessAllowedAceEx(
                self.0.as_mut_ptr().cast(),
                ACL_REVISION,
                flags,
                mask,
                sid.ptr(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn as_ptr(&self) -> *const ACL {
        self.0.as_ptr().cast()
    }
}

/// A SID copied into memory of our own (DWORD-aligned, like the system's).
pub(crate) struct Sid(Vec<u32>);

impl Sid {
    fn ptr(&self) -> PSID {
        // The API takes a mutable pointer but only reads a SID passed in.
        self.0.as_ptr() as PSID
    }

    fn len(&self) -> usize {
        // SAFETY: `self` holds a valid SID.
        unsafe { GetLengthSid(self.ptr()) as usize }
    }

    /// A well-known SID such as SYSTEM (`WinLocalSystemSid`) or Everyone (`WinWorldSid`).
    pub(crate) fn well_known(kind: WELL_KNOWN_SID_TYPE) -> io::Result<Self> {
        let mut buf = vec![0u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(4)];
        let mut size = SECURITY_MAX_SID_SIZE;
        // SAFETY: `buf` has room for the largest SID; no domain SID is needed for these.
        if unsafe { CreateWellKnownSid(kind, null_mut(), buf.as_mut_ptr().cast(), &mut size) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buf))
    }

    /// The user this process runs as.
    fn current_user() -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the current-process pseudo handle needs no closing; `token` is a valid out
        // pointer and is closed by `Token` below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Token(token);
        let mut len = 0u32;
        // SAFETY: a size query (no buffer); it fails with ERROR_INSUFFICIENT_BUFFER by design
        // and sets `len`.
        unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        // u64: TOKEN_USER holds a pointer.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buf` is at least `len` bytes and pointer-aligned.
        if unsafe {
            GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success `buf` starts with a TOKEN_USER whose SID points into `buf`.
        let sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        Self::copy_of(sid)
    }

    fn copy_of(sid: PSID) -> io::Result<Self> {
        // SAFETY: `sid` is a valid SID (from the token information that is still alive).
        let len = unsafe { GetLengthSid(sid) };
        let mut buf = vec![0u32; (len as usize).div_ceil(4)];
        // SAFETY: `buf` is at least `len` bytes; `sid` is valid.
        if unsafe { CopySid(len, buf.as_mut_ptr().cast(), sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buf))
    }

    fn is(&self, other: PSID) -> bool {
        // SAFETY: both are valid SIDs.
        unsafe { EqualSid(self.ptr(), other) != 0 }
    }
}

/// The two principals the data directory is for.
pub(crate) struct Identities {
    pub(crate) user: Sid,
    pub(crate) system: Sid,
}

impl Identities {
    pub(crate) fn current() -> io::Result<Self> {
        Ok(Self {
            user: Sid::current_user()?,
            system: Sid::well_known(WinLocalSystemSid)?,
        })
    }

    fn classify(&self, sid: PSID) -> Who {
        if self.user.is(sid) {
            Who::User
        } else if self.system.is(sid) {
            Who::System
        } else {
            Who::Other
        }
    }
}

/// Closes a token handle.
struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: an open handle from OpenProcessToken, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Frees memory the system allocated with LocalAlloc.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: a block from GetNamedSecurityInfoW, freed once.
        unsafe { LocalFree(self.0) };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Test helper: give `path` an explicit entry for Everyone on top of what it inherits, the
/// way a tool (or a user in Explorer) might.
#[cfg(test)]
pub(crate) fn grant_everyone_read(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::WinWorldSid;
    use windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_READ;
    let everyone = Sid::well_known(WinWorldSid)?;
    let mut acl = AclBuf::new(&[&everyone])?;
    acl.allow(&everyone, 0, FILE_GENERIC_READ)?;
    set_dacl(path, acl.as_ptr(), UNPROTECTED_DACL_SECURITY_INFORMATION)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aces(path: &Path) -> Vec<Ace> {
        read_dacl_of(path).unwrap().aces.unwrap()
    }

    fn assert_owner_only_root(dir: &Path) {
        let dacl = read_dacl_of(dir).unwrap();
        assert!(dacl.protected, "inherits from its parent: {dacl:?}");
        let aces = dacl.aces.unwrap();
        assert_eq!(aces.len(), 2, "{aces:?}");
        for ace in &aces {
            assert!(ace.is_allow(), "{ace:?}");
            assert!(!ace.is_inherited(), "{ace:?}");
            assert_eq!(ace.flags, INHERIT_TO_CHILDREN, "{ace:?}");
            assert_eq!(ace.mask, FILE_ALL_ACCESS, "{ace:?}");
        }
        let whos: Vec<Who> = aces.iter().map(|a| a.who).collect();
        assert!(
            whos.contains(&Who::User) && whos.contains(&Who::System),
            "{whos:?}"
        );
    }

    /// Only inherited entries, all for the user or SYSTEM.
    fn assert_inherits_owner_only(path: &Path) {
        let dacl = read_dacl_of(path).unwrap();
        assert!(!dacl.protected, "{}: {dacl:?}", path.display());
        let aces = dacl.aces.unwrap();
        assert!(!aces.is_empty());
        for ace in &aces {
            assert!(
                ace.is_allow() && ace.is_inherited(),
                "{}: {ace:?}",
                path.display()
            );
            assert_ne!(ace.who, Who::Other, "{}: {ace:?}", path.display());
        }
    }

    #[test]
    fn a_dir_gets_a_protected_dacl_for_the_user_and_system_only() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir(&data).unwrap();
        // As 0.1.0 left it: whatever %TEMP% / the profile hands down.
        let before = read_dacl_of(&data).unwrap();
        assert!(!before.protected);
        assert!(!before.is_owner_only_root());

        assert!(secure_dir(&data).unwrap(), "rewritten");
        assert_owner_only_root(&data);
        // Idempotent: the second start leaves it alone.
        assert!(!secure_dir(&data).unwrap(), "already private");
        assert_owner_only_root(&data);
    }

    #[test]
    fn what_is_created_in_it_afterwards_inherits_it() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir(&data).unwrap();
        secure_dir(&data).unwrap();

        std::fs::write(data.join("node.key"), b"secret").unwrap();
        std::fs::create_dir_all(data.join("tls")).unwrap();
        std::fs::write(data.join("tls").join("bridge_key.der"), b"secret").unwrap();
        for path in ["node.key", "tls", "tls/bridge_key.der"] {
            assert_inherits_owner_only(&data.join(path));
        }
    }

    #[test]
    fn files_left_by_an_older_version_are_repaired() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(data.join("logs")).unwrap();
        std::fs::write(data.join("lightning.db"), b"secret").unwrap();
        std::fs::write(data.join("logs").join("lightning.log"), b"secret").unwrap();
        std::fs::write(data.join("config.toml"), b"secret").unwrap();
        grant_everyone_read(&data.join("config.toml")).unwrap();
        assert!(aces(&data.join("config.toml"))
            .iter()
            .any(|a| a.who == Who::Other && !a.is_inherited()));

        // The directory's new DACL replaces what its contents inherited...
        assert!(secure_dir(&data).unwrap());
        for path in ["lightning.db", "logs", "logs/lightning.log"] {
            assert_inherits_owner_only(&data.join(path));
        }
        // ...but an entry of a file's own stays until the file is repaired.
        assert!(!read_dacl_of(&data.join("config.toml"))
            .unwrap()
            .only_user_and_system());
        assert!(repair_child(&data.join("config.toml")).unwrap());
        assert_inherits_owner_only(&data.join("config.toml"));
        assert!(
            !repair_child(&data.join("config.toml")).unwrap(),
            "idempotent"
        );
        assert!(!repair_child(&data.join("lightning.db")).unwrap());
    }
}
