//! Linux-only pre-Cargo process guard for the commit hook. No Cargo dependencies.
use std::{
    io,
    path::Path,
    process::{Command, ExitCode},
};

fn main() -> ExitCode {
    if let Err(error) = launch() {
        eprintln!("Offline commit guard: {error}");
    }
    ExitCode::FAILURE
}

fn launch() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute executable",
        )
    })?;
    if !Path::new(&program).is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable must be an absolute path",
        ));
    }
    platform::exec(Command::new(program).args(args))
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")))]
mod platform {
    use std::{io, process::Command};

    pub fn exec(_command: &mut Command) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no offline enforcement on this platform",
        ))
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
mod platform {
    use std::{
        ffi::{CStr, c_int, c_uint, c_void},
        fs, io,
        os::unix::{ffi::OsStrExt, process::CommandExt},
        process::Command,
        ptr::{self, NonNull},
    };

    const ALLOW: u32 = 0x7fff_0000;
    const DENY_EPERM: u32 = 0x0005_0001;
    const CMP_NE: c_int = 1;
    const AF_UNIX: u64 = 1;
    const CLOSE_RANGE_UNSHARE: c_uint = 2;
    const DENIED: &[&CStr] = &[
        c"connect",
        c"bind",
        c"sendto",
        c"sendmsg",
        c"sendmmsg",
        c"io_uring_setup",
        c"io_uring_enter",
        c"io_uring_register",
        c"pidfd_getfd",
        c"ptrace",
        c"process_vm_writev",
    ];

    #[repr(C)]
    struct Argument {
        index: c_uint,
        operation: c_int,
        a: u64,
        b: u64,
    }

    #[link(name = "libseccomp.so.2", kind = "dylib", modifiers = "+verbatim")]
    unsafe extern "C" {
        fn seccomp_init(default_action: u32) -> *mut c_void;
        fn seccomp_release(context: *mut c_void);
        fn seccomp_syscall_resolve_name(name: *const std::ffi::c_char) -> c_int;
        fn seccomp_rule_add_array(
            context: *mut c_void,
            action: u32,
            syscall: c_int,
            count: c_uint,
            comparisons: *const Argument,
        ) -> c_int;
        fn seccomp_load(context: *mut c_void) -> c_int;
    }

    unsafe extern "C" {
        fn close_range(first: c_uint, last: c_uint, flags: c_uint) -> c_int;
    }

    struct Filter(NonNull<c_void>);

    impl Filter {
        fn new() -> io::Result<Self> {
            // SAFETY: libseccomp owns the matching allocation until release.
            let context = unsafe { seccomp_init(ALLOW) };
            NonNull::new(context)
                .map(Self)
                .ok_or_else(|| io::Error::other("cannot initialize the kernel network filter"))
        }

        fn deny(&self, name: &CStr, comparison: Option<&Argument>) -> io::Result<()> {
            // SAFETY: the C string is NUL-terminated and lives through the call.
            let syscall = unsafe { seccomp_syscall_resolve_name(name.as_ptr()) };
            if syscall < 0 {
                return Err(io::Error::other(format!("unknown syscall {name:?}")));
            }
            let count = u32::from(comparison.is_some());
            let argument = comparison.map_or(ptr::null(), ptr::from_ref);
            // SAFETY: the context is owned, and the argument pointer/count agree.
            let code = unsafe {
                seccomp_rule_add_array(self.0.as_ptr(), DENY_EPERM, syscall, count, argument)
            };
            checked(code).map_err(|error| io::Error::other(format!("deny {name:?}: {error}")))
        }

        fn load(&self) -> io::Result<()> {
            // SAFETY: context and its rules remain alive for the duration of the call.
            checked(unsafe { seccomp_load(self.0.as_ptr()) })
                .map_err(|error| io::Error::other(format!("install network filter: {error}")))
        }
    }

    impl Drop for Filter {
        fn drop(&mut self) {
            // SAFETY: Filter owns this context until this single release.
            unsafe { seccomp_release(self.0.as_ptr()) };
        }
    }

    fn checked(code: c_int) -> io::Result<()> {
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(-code))
        }
    }

    fn reject_stdio_sockets() -> io::Result<()> {
        for fd in 0..=2 {
            let from = fs::read_link(format!("/proc/self/fd/{fd}"))?;
            if from.as_os_str().as_bytes().starts_with(b"socket:[") {
                return Err(io::Error::other(format!(
                    "inherited socket at stdio fd {fd}"
                )));
            }
        }
        Ok(())
    }

    fn close_inherited_descriptors() -> io::Result<()> {
        reject_stdio_sockets()?;
        // SAFETY: no Rust-owned descriptor is retained beyond stdio at this point.
        let code = unsafe { close_range(3, c_uint::MAX, CLOSE_RANGE_UNSHARE) };
        if code == 0 {
            Ok(())
        } else {
            let error = io::Error::last_os_error();
            Err(io::Error::other(format!(
                "close inherited descriptors: {error}"
            )))
        }
    }

    fn restrict_network() -> io::Result<()> {
        let filter = Filter::new()?;
        let not_unix = Argument {
            index: 0,
            operation: CMP_NE,
            a: AF_UNIX,
            b: 0,
        };
        for call in [c"socket", c"socketpair"] {
            filter.deny(call, Some(&not_unix))?;
        }
        for call in DENIED {
            filter.deny(call, None)?;
        }
        filter.load()
    }

    pub fn exec(command: &mut Command) -> io::Result<()> {
        close_inherited_descriptors()?;
        restrict_network()?;
        Err(command.exec())
    }
}
