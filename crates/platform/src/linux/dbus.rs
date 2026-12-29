//! Just enough of D-Bus, through the system's libdbus-1: call a method, tell without waiting, and wait for signals.
//! A connection belongs to one thread; whoever waits for signals keeps one for that alone.
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::ptr::null_mut;

/// How long a call may take. A program that hangs must not keep the caller for ever.
const TIMEOUT_MS: c_int = 2000;
const SIGNAL: c_int = 4;

#[repr(C)]
struct DBusError {
    name: *const c_char,
    _message: *const c_char,
    _flags: c_uint,
    _padding: *mut c_void,
}

/// Room for libdbus' iterator, with some to spare. Only the library looks inside.
#[repr(C)]
struct Iter {
    _room: [*mut c_void; 16],
}
impl Iter {
    fn new() -> Iter {
        Iter { _room: [null_mut(); 16] }
    }
}

#[repr(C)]
union Basic {
    boolean: c_uint,
    byte: u8,
    int16: i16,
    uint16: u16,
    int32: i32,
    uint32: u32,
    int64: i64,
    uint64: u64,
    double: f64,
    string: *const c_char,
}

#[link(name = "dbus-1")]
extern "C" {
    fn dbus_threads_init_default() -> c_uint;
    fn dbus_error_init(error: *mut DBusError);
    fn dbus_error_free(error: *mut DBusError);
    fn dbus_bus_get_private(bus: c_int, error: *mut DBusError) -> *mut c_void;
    fn dbus_bus_add_match(connection: *mut c_void, rule: *const c_char, error: *mut DBusError);
    fn dbus_connection_set_exit_on_disconnect(connection: *mut c_void, exit: c_uint);
    fn dbus_connection_close(connection: *mut c_void);
    fn dbus_connection_unref(connection: *mut c_void);
    fn dbus_connection_send(connection: *mut c_void, message: *mut c_void, serial: *mut u32) -> c_uint;
    fn dbus_connection_send_with_reply_and_block(connection: *mut c_void, message: *mut c_void, timeout_ms: c_int, error: *mut DBusError) -> *mut c_void;
    fn dbus_connection_flush(connection: *mut c_void);
    fn dbus_connection_read_write(connection: *mut c_void, timeout_ms: c_int) -> c_uint;
    fn dbus_connection_pop_message(connection: *mut c_void) -> *mut c_void;
    fn dbus_message_new_method_call(to: *const c_char, path: *const c_char, interface: *const c_char, method: *const c_char) -> *mut c_void;
    fn dbus_message_set_no_reply(message: *mut c_void, no_reply: c_uint);
    fn dbus_message_get_type(message: *mut c_void) -> c_int;
    fn dbus_message_get_member(message: *mut c_void) -> *const c_char;
    fn dbus_message_unref(message: *mut c_void);
    fn dbus_message_iter_init(message: *mut c_void, iter: *mut Iter) -> c_uint;
    fn dbus_message_iter_init_append(message: *mut c_void, iter: *mut Iter);
    fn dbus_message_iter_append_basic(iter: *mut Iter, kind: c_int, value: *const c_void) -> c_uint;
    fn dbus_message_iter_open_container(iter: *mut Iter, kind: c_int, signature: *const c_char, inside: *mut Iter) -> c_uint;
    fn dbus_message_iter_close_container(iter: *mut Iter, inside: *mut Iter) -> c_uint;
    fn dbus_message_iter_get_arg_type(iter: *mut Iter) -> c_int;
    fn dbus_message_iter_get_element_type(iter: *mut Iter) -> c_int;
    fn dbus_message_iter_get_basic(iter: *mut Iter, value: *mut c_void);
    fn dbus_message_iter_recurse(iter: *mut Iter, inside: *mut Iter);
    fn dbus_message_iter_next(iter: *mut Iter) -> c_uint;
}

/// What a message carries. A variant is opened, and what was inside stands in its place.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Double(f64),
    /// Also object paths and signatures.
    Str(String),
    Array(Vec<Value>),
    Dict(Vec<(Value, Value)>),
    Struct(Vec<Value>),
}
impl Value {
    /// The entry of a dictionary with text keys.
    pub fn get(&self, key: &str) -> Option<&Value> {
        let Value::Dict(entries) = self else { return None };
        entries.iter().find(|(k, _)| k.text() == Some(key)).map(|(_, v)| v)
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn flag(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    /// Any kind of number; senders are not particular about which.
    pub fn int(&self) -> Option<i64> {
        match *self {
            Value::Int(v) => Some(v),
            Value::UInt(v) => Some(v.min(i64::MAX as u64) as i64),
            Value::Double(v) => Some(v as i64),
            _ => None,
        }
    }
    /// The items of an array or a struct.
    pub fn items(&self) -> &[Value] {
        match self {
            Value::Array(v) | Value::Struct(v) => v,
            _ => &[],
        }
    }
}

/// Everything from where the iterator stands to the end of its container.
unsafe fn values(iter: &mut Iter) -> Vec<Value> {
    let mut out = vec![];
    loop {
        let kind = dbus_message_iter_get_arg_type(iter);
        if kind == 0 {
            return out;
        }
        out.extend(value(iter, kind as u8));
        dbus_message_iter_next(iter);
    }
}
unsafe fn value(iter: &mut Iter, kind: u8) -> Option<Value> {
    match kind {
        b'a' | b'r' | b'e' | b'v' => {
            let dictionary = kind == b'a' && dbus_message_iter_get_element_type(iter) == c_int::from(b'e');
            let mut inside = Iter::new();
            dbus_message_iter_recurse(iter, &mut inside);
            let mut items = values(&mut inside);
            match kind {
                b'v' => items.pop(),
                b'a' if dictionary => Some(Value::Dict(items.into_iter().filter_map(pair).collect())),
                b'a' => Some(Value::Array(items)),
                _ => Some(Value::Struct(items)),
            }
        }
        // Reading a file descriptor would hand us one that nobody closes.
        b'h' => None,
        _ => {
            let mut b = Basic { uint64: 0 };
            dbus_message_iter_get_basic(iter, std::ptr::from_mut(&mut b).cast());
            Some(match kind {
                b'b' => Value::Bool(b.boolean != 0),
                b'y' => Value::UInt(b.byte.into()),
                b'n' => Value::Int(b.int16.into()),
                b'q' => Value::UInt(b.uint16.into()),
                b'i' => Value::Int(b.int32.into()),
                b'u' => Value::UInt(b.uint32.into()),
                b'x' => Value::Int(b.int64),
                b't' => Value::UInt(b.uint64),
                b'd' => Value::Double(b.double),
                b's' | b'o' | b'g' => Value::Str(CStr::from_ptr(b.string).to_string_lossy().into_owned()),
                _ => return None,
            })
        }
    }
}
fn pair(entry: Value) -> Option<(Value, Value)> {
    let Value::Struct(both) = entry else { return None };
    let mut both = both.into_iter();
    Some((both.next()?, both.next()?))
}

/// An argument of a call.
#[derive(Debug, PartialEq)]
pub enum Arg<'a> {
    Str(&'a str),
    Path(&'a str),
    I64(i64),
    U32(u32),
    /// Text inside a variant, as setting a property wants it.
    Variant(&'a str),
}

/// libdbus ends the program over an object path that is none, and others send what they like.
pub fn is_path(s: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    s == "/" || s.strip_prefix('/').is_some_and(|rest| rest.split('/').all(part))
}

fn append_text(iter: &mut Iter, kind: u8, text: &str) -> bool {
    let Ok(text) = CString::new(text) else { return false };
    let pointer = text.as_ptr();
    // libdbus wants the address of the pointer.
    unsafe { dbus_message_iter_append_basic(iter, kind.into(), std::ptr::from_ref(&pointer).cast()) != 0 }
}

fn append_variant(iter: &mut Iter, text: &str) -> bool {
    // Looked at first: a container that was opened must not be left half done.
    if text.contains('\0') {
        return false;
    }
    let mut inside = Iter::new();
    unsafe {
        if dbus_message_iter_open_container(iter, c_int::from(b'v'), c"s".as_ptr(), &mut inside) == 0 {
            return false;
        }
        let added = append_text(&mut inside, b's', text);
        dbus_message_iter_close_container(iter, &mut inside) != 0 && added
    }
}

struct Message(*mut c_void);
impl Drop for Message {
    fn drop(&mut self) {
        unsafe { dbus_message_unref(self.0) };
    }
}
impl Message {
    fn call(to: &str, path: &str, interface: &str, method: &str, args: &[Arg]) -> Option<Message> {
        let [to, path, interface, method] = [CString::new(to).ok()?, CString::new(path).ok()?, CString::new(interface).ok()?, CString::new(method).ok()?];
        let raw = unsafe { dbus_message_new_method_call(to.as_ptr(), path.as_ptr(), interface.as_ptr(), method.as_ptr()) };
        if raw.is_null() {
            return None;
        }
        let message = Message(raw);
        let mut iter = Iter::new();
        unsafe { dbus_message_iter_init_append(message.0, &mut iter) };
        for arg in args {
            let added = match *arg {
                Arg::Str(s) => append_text(&mut iter, b's', s),
                Arg::Path(s) => is_path(s) && append_text(&mut iter, b'o', s),
                Arg::I64(v) => unsafe { dbus_message_iter_append_basic(&mut iter, c_int::from(b'x'), std::ptr::from_ref(&v).cast()) != 0 },
                Arg::U32(v) => unsafe { dbus_message_iter_append_basic(&mut iter, c_int::from(b'u'), std::ptr::from_ref(&v).cast()) != 0 },
                Arg::Variant(s) => append_variant(&mut iter, s),
            };
            if !added {
                return None;
            }
        }
        Some(message)
    }
    fn args(&self) -> Vec<Value> {
        let mut iter = Iter::new();
        // False for a message with nothing in it.
        if unsafe { dbus_message_iter_init(self.0, &mut iter) } == 0 {
            return vec![];
        }
        unsafe { values(&mut iter) }
    }
}

/// Runs what reports through a `DBusError`. The words of it are dropped: nobody could act on them.
fn checked<T>(f: impl FnOnce(*mut DBusError) -> T) -> Option<T> {
    let mut error = DBusError { name: std::ptr::null(), _message: std::ptr::null(), _flags: 0, _padding: null_mut() };
    unsafe { dbus_error_init(&mut error) };
    let out = f(&mut error);
    let failed = !error.name.is_null();
    unsafe { dbus_error_free(&mut error) };
    (!failed).then_some(out)
}

#[derive(Clone, Copy)]
pub enum Bus {
    Session,
    System,
}

pub struct Signal {
    pub member: String,
    pub args: Vec<Value>,
}

pub struct Connection(*mut c_void);
// It is moved to its thread, never shared, and libdbus locks for itself once told about threads.
unsafe impl Send for Connection {}
impl Drop for Connection {
    fn drop(&mut self) {
        unsafe {
            dbus_connection_close(self.0);
            dbus_connection_unref(self.0);
        }
    }
}
impl Connection {
    /// A connection of one's own. `None` without such a bus.
    pub fn open(bus: Bus) -> Option<Connection> {
        unsafe { dbus_threads_init_default() };
        let raw = checked(|e| unsafe { dbus_bus_get_private(bus as c_int, e) })?;
        if raw.is_null() {
            return None;
        }
        // Otherwise libdbus ends the program when the bus goes away.
        unsafe { dbus_connection_set_exit_on_disconnect(raw, 0) };
        Some(Connection(raw))
    }
    /// Has the signals that fit the rule sent here, for `signal` to return.
    pub fn listen(&self, rule: &str) -> bool {
        let Ok(rule) = CString::new(rule) else { return false };
        checked(|e| unsafe { dbus_bus_add_match(self.0, rule.as_ptr(), e) }).is_some()
    }
    /// Calls a method and waits, but not for ever, for what comes back. `None` if that is an error.
    pub fn call(&self, to: &str, path: &str, interface: &str, method: &str, args: &[Arg]) -> Option<Vec<Value>> {
        let message = Message::call(to, path, interface, method, args)?;
        let raw = checked(|e| unsafe { dbus_connection_send_with_reply_and_block(self.0, message.0, TIMEOUT_MS, e) })?;
        if raw.is_null() {
            return None;
        }
        Some(Message(raw).args())
    }
    /// Calls a method without waiting for anything to come of it.
    pub fn tell(&self, to: &str, path: &str, interface: &str, method: &str, args: &[Arg]) {
        let Some(message) = Message::call(to, path, interface, method, args) else { return };
        unsafe {
            dbus_message_set_no_reply(message.0, 1);
            if dbus_connection_send(self.0, message.0, null_mut()) != 0 {
                dbus_connection_flush(self.0);
            }
        }
    }
    /// Sleeps until a signal comes. `None` when the bus is gone.
    pub fn signal(&self) -> Option<Signal> {
        loop {
            let raw = unsafe { dbus_connection_pop_message(self.0) };
            if raw.is_null() {
                if unsafe { dbus_connection_read_write(self.0, -1) } == 0 {
                    return None;
                }
                continue;
            }
            let message = Message(raw);
            let member = unsafe { dbus_message_get_member(message.0) };
            if unsafe { dbus_message_get_type(message.0) } == SIGNAL && !member.is_null() {
                let member = unsafe { CStr::from_ptr(member) }.to_string_lossy().into_owned();
                return Some(Signal { member, args: message.args() });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_real_object_path_is_one() {
        assert!(["/", "/a", "/org/mpris/MediaPlayer2/Track_1"].iter().all(|p| is_path(p)));
        assert!(!["", "a", "//", "/a/", "/a//b", "spotify:track:1", "/a-b"].iter().any(|p| is_path(p)));
    }

    #[test]
    fn values_are_read_by_their_kind() {
        let d = Value::Dict(vec![(Value::Str("n".into()), Value::UInt(u64::MAX))]);
        assert_eq!(d.get("n").and_then(Value::int), Some(i64::MAX));
        assert_eq!(d.get("m"), None);
        assert_eq!(Value::Bool(true).text(), None);
        assert_eq!(Value::Struct(vec![Value::Bool(true)]).items().first().and_then(Value::flag), Some(true));
    }
}
