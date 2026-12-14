mod log;
use libc::{self as c, c_char, c_void};
use std::{
    cell::{Cell, UnsafeCell},
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicI32, AtomicU8, Ordering::SeqCst},
    },
};

type Ptr = *mut c_void;
type Argv = *const *const c_char;
type Callback = unsafe extern "C" fn(Ptr) -> i32;
type Status = *mut i32;
type Usage = *mut c::rusage;

// Resolve before entering any fork path. Missing symbols fail with ENOSYS.
macro_rules! originals {
    ($($name:ident($($arg:ty),*)),*) => {
        struct Hooks { $($name:Option<unsafe extern "C" fn($($arg),*)->i32>),* }
        impl Hooks {
            unsafe fn load()->Self {
                Self { $($name: unsafe {
                    std::mem::transmute::<Ptr,Option<unsafe extern "C" fn($($arg),*)->i32>>(
                        c::dlsym(c::RTLD_NEXT,concat!(stringify!($name),"\0").as_ptr().cast()))
                }),* }
            }
        }
    }
}
originals!(
    fork(),
    execve(*const c_char, Argv, Argv),
    execvp(*const c_char, Argv),
    execv(*const c_char, Argv),
    wait(Status),
    waitpid(i32, Status, i32),
    wait3(Status, i32, Usage),
    wait4(i32, Status, i32, Usage),
    waitid(c::idtype_t, c::id_t, *mut c::siginfo_t, i32)
);
type CloneFn = unsafe extern "C" fn(Option<Callback>, Ptr, i32, Ptr, ...) -> i32;
static HOOKS: OnceLock<Hooks> = OnceLock::new();
static CLONE: OnceLock<CloneFn> = OnceLock::new();
macro_rules! original {
    ($name:ident) => {
        match HOOKS.get().and_then(|h| h.$name) {
            Some(f) => f,
            None => return unavailable(),
        }
    };
}
fn unavailable() -> i32 {
    unsafe { *c::__errno_location() = c::ENOSYS };
    -1
}

const FREE: u8 = 0;
const RESERVED: u8 = 1;
const ACTIVE: u8 = 2;
const READY: u8 = 3;
const FAILED: u8 = 4;
const REAPING: u8 = 5;

struct Record {
    state: AtomicU8,
    parent: AtomicI32,
    pid: AtomicI32,
    data: UnsafeCell<Data>,
}
struct Data {
    start: i64,
    utc: i64,
    command: [u8; 256],
    args: [u8; 2048],
    callback: Option<Callback>,
    arg: Ptr,
}
// The reserving process initializes Data, then only the child updates it.
// A terminal wait and READY -> REAPING precede the parent's read.
unsafe impl Sync for Record {}
static TABLE: OnceLock<&'static [Record]> = OnceLock::new();
thread_local! {
    static CURRENT:Cell<Option<&'static Record>>=const {Cell::new(None)};
    static EXECUTING:Cell<bool>=const {Cell::new(false)};
}
#[used]
#[unsafe(link_section = ".init_array")]
static INIT: unsafe extern "C" fn() = init;
unsafe extern "C" fn init() {
    unsafe {
        let _ = HOOKS.set(Hooks::load());
        let symbol = c::dlsym(c::RTLD_NEXT, c"clone".as_ptr());
        if !symbol.is_null() {
            let _ = CLONE.set(std::mem::transmute::<Ptr, CloneFn>(symbol));
        }
        if !log::configure() {
            return;
        }
        const COUNT: usize = 256;
        let mem = c::mmap(
            ptr::null_mut(),
            size_of::<Record>() * COUNT,
            c::PROT_READ | c::PROT_WRITE,
            c::MAP_SHARED | c::MAP_ANONYMOUS,
            -1,
            0,
        );
        // Anonymous pages start zeroed, a valid FREE record including None and null.
        if mem != c::MAP_FAILED {
            let _ = TABLE.set(std::slice::from_raw_parts(mem.cast(), COUNT));
        }
    }
}
fn records() -> &'static [Record] {
    TABLE.get().copied().unwrap_or_default()
}
fn clock(id: c::clockid_t) -> c::timespec {
    unsafe {
        let mut ts = std::mem::zeroed();
        c::clock_gettime(id, &mut ts);
        ts
    }
}
fn millis() -> i64 {
    let ts = clock(c::CLOCK_MONOTONIC);
    ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000
}
fn reserve(callback: Option<Callback>, arg: Ptr) -> Option<&'static Record> {
    let r = records().iter().find(|r| {
        r.state
            .compare_exchange(FREE, RESERVED, SeqCst, SeqCst)
            .is_ok()
    })?;
    unsafe {
        r.parent.store(c::getpid(), SeqCst);
        r.pid.store(0, SeqCst);
        let d = &mut *r.data.get();
        d.start = millis();
        d.utc = clock(c::CLOCK_REALTIME).tv_sec;
        d.callback = callback;
        d.arg = arg;
    }
    r.state.store(ACTIVE, SeqCst);
    Some(r)
}
fn child(slot: Option<&'static Record>) {
    CURRENT.set(slot);
    if let Some(r) = slot {
        r.pid.store(unsafe { c::getpid() }, SeqCst)
    }
}
fn parent(slot: Option<&Record>, pid: i32) {
    if let Some(r) = slot {
        if pid < 0 {
            r.state.store(FREE, SeqCst)
        } else {
            let _ = r.pid.compare_exchange(0, pid, SeqCst, SeqCst);
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn fork() -> i32 {
    let next = original!(fork);
    let slot = reserve(None, ptr::null_mut());
    let pid = unsafe { next() };
    if pid == 0 {
        child(slot)
    } else {
        parent(slot, pid)
    }
    pid
}
#[unsafe(no_mangle)]
extern "C" fn vfork() -> i32 {
    fork()
}

unsafe extern "C" fn trampoline(arg: Ptr) -> i32 {
    unsafe {
        let r = &*arg.cast::<Record>();
        child(Some(r));
        let Data { callback, arg, .. } = *r.data.get();
        match callback {
            Some(f) => f(arg),
            None => -1,
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn clone(
    mut callback: Option<Callback>,
    stack: Ptr,
    flags: i32,
    mut arg: Ptr,
    mut ap: ...
) -> i32 {
    let Some(next) = CLONE.get() else {
        return unavailable();
    };
    let last = c::CLONE_CHILD_SETTID | c::CLONE_CHILD_CLEARTID;
    let mut optional = |mask| {
        if flags & mask != 0 {
            unsafe { ap.next_arg::<Ptr>() }
        } else {
            ptr::null_mut()
        }
    };
    let ptid = optional(c::CLONE_PARENT_SETTID | c::CLONE_PIDFD | c::CLONE_SETTLS | last);
    let tls = optional(c::CLONE_SETTLS | last);
    let ctid = optional(last);
    let slot =
        if flags & (c::CLONE_VM | c::CLONE_THREAD | c::CLONE_PARENT) == 0 && callback.is_some() {
            reserve(callback, arg)
        } else {
            None
        };
    if let Some(r) = slot {
        callback = Some(trampoline);
        arg = ptr::from_ref(r).cast_mut().cast();
    }
    let pid = unsafe { next(callback, stack, flags, arg, ptid, tls, ctid) };
    parent(slot, pid);
    pid
}

unsafe fn copy(dst: &mut [u8], src: *const c_char) -> usize {
    unsafe {
        let n = c::strnlen(src, dst.len() - 1);
        ptr::copy_nonoverlapping(src.cast(), dst.as_mut_ptr(), n);
        dst[n] = 0;
        n
    }
}
unsafe fn publish(r: &Record, file: *const c_char, av: Argv) {
    unsafe {
        let d = &mut *r.data.get();
        let has_args = !av.is_null() && !(*av).is_null();
        let name = if has_args {
            *av
        } else if file.is_null() {
            c"".as_ptr()
        } else {
            file
        };
        let slash = c::strrchr(name, b'/' as i32);
        copy(
            &mut d.command,
            if slash.is_null() { name } else { slash.add(1) },
        );
        d.args[0] = 0;
        let mut n = 0;
        if has_args {
            let mut i = 1;
            while n < d.args.len() - 1 && !(*av.add(i)).is_null() {
                if i > 1 {
                    d.args[n] = b' ';
                    n += 1;
                }
                n += copy(&mut d.args[n..], *av.add(i));
                i += 1;
            }
        }
    }
    r.state.store(READY, SeqCst);
}
unsafe fn execute(file: *const c_char, av: Argv, call: impl FnOnce() -> i32) -> i32 {
    if EXECUTING.replace(true) {
        return call();
    }
    unsafe {
        let slot = CURRENT.get().filter(|r| r.pid.load(SeqCst) == c::getpid());
        if let Some(r) = slot {
            publish(r, file, av)
        }
        let result = call();
        let saved = *c::__errno_location();
        if let Some(r) = slot {
            r.state.store(FAILED, SeqCst);
            log::emit(&*r.data.get(), saved)
        }
        EXECUTING.set(false);
        *c::__errno_location() = saved;
        result
    }
}
macro_rules! exec_hook {
    ($name:ident $(,$env:ident)?)=>{
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(file:*const c_char,av:Argv $(,$env:Argv)?)->i32{
            let next=original!($name);
            unsafe{execute(file,av,||next(file,av $(,$env)?))}
        }
    }
}
exec_hook!(execve, env);
exec_hook!(execvp);
exec_hook!(execv);

fn finish(pid: i32, code: i32) {
    let saved = unsafe { *c::__errno_location() };
    for r in records() {
        let state = r.state.load(SeqCst);
        if !(ACTIVE..REAPING).contains(&state)
            || r.pid.load(SeqCst) != pid
            || r.parent.load(SeqCst) != unsafe { c::getpid() }
        {
            continue;
        }
        if r.state
            .compare_exchange(state, REAPING, SeqCst, SeqCst)
            .is_err()
        {
            continue;
        }
        if state == READY {
            unsafe { log::emit(&*r.data.get(), code) }
        }
        r.state.store(FREE, SeqCst);
        break;
    }
    unsafe { *c::__errno_location() = saved }
}
unsafe fn reap(status: Status, call: impl FnOnce(Status) -> i32) -> i32 {
    let mut tmp = 0;
    let s = if status.is_null() { &mut tmp } else { status };
    let pid = call(s);
    if pid > 0 {
        let value = unsafe { *s };
        if c::WIFEXITED(value) {
            finish(pid, c::WEXITSTATUS(value))
        } else if c::WIFSIGNALED(value) {
            finish(pid, c::WTERMSIG(value))
        }
    }
    pid
}
#[unsafe(no_mangle)]
unsafe extern "C" fn wait(s: Status) -> i32 {
    let next = original!(wait);
    unsafe { reap(s, |p| next(p)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn waitpid(pid: i32, s: Status, options: i32) -> i32 {
    let next = original!(waitpid);
    unsafe { reap(s, |p| next(pid, p, options)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn wait3(s: Status, options: i32, usage: Usage) -> i32 {
    let next = original!(wait3);
    unsafe { reap(s, |p| next(p, options, usage)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn wait4(pid: i32, s: Status, options: i32, usage: Usage) -> i32 {
    let next = original!(wait4);
    unsafe { reap(s, |p| next(pid, p, options, usage)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn waitid(
    kind: c::idtype_t,
    id: c::id_t,
    info: *mut c::siginfo_t,
    options: i32,
) -> i32 {
    let next = original!(waitid);
    unsafe {
        let mut tmp = std::mem::zeroed();
        let info = if info.is_null() { &mut tmp } else { info };
        let result = next(kind, id, info, options);
        if result == 0
            && options & c::WNOWAIT == 0
            && (*info).si_pid() > 0
            && matches!(
                (*info).si_code,
                c::CLD_EXITED | c::CLD_KILLED | c::CLD_DUMPED
            )
        {
            finish((*info).si_pid(), (*info).si_status())
        }
        result
    }
}
