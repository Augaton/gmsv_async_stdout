//! Reads a setting of the server through Lua, whose C API is exported by `lua_shared`.

use std::{
	ffi::{CStr, c_char, c_int, c_void},
	mem,
};

/// Address of a function of the `lua_shared` library that the server has loaded.
#[cfg(target_os = "linux")]
fn function(name: &CStr) -> Option<*mut c_void> {
	use std::{ffi::CString, fs};

	// It can only be opened again with the path it was loaded from, which depends on the branch
	let maps = fs::read_to_string("/proc/self/maps").ok()?;
	let path = maps
		.lines()
		.filter_map(|line| line.find('/').map(|start| &line[start..]))
		.find(|path| path.ends_with("/lua_shared_srv.so") || path.ends_with("/lua_shared.so"))?;
	let path = CString::new(path).ok()?;

	let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD) };
	if library.is_null() {
		return None;
	}
	let function = unsafe { libc::dlsym(library, name.as_ptr()) };
	// The server keeps the library loaded
	unsafe { libc::dlclose(library) };
	(!function.is_null()).then_some(function)
}

/// Address of a function of the `lua_shared` library that the server has loaded.
#[cfg(windows)]
fn function(name: &CStr) -> Option<*mut c_void> {
	#[link(name = "kernel32")]
	unsafe extern "system" {
		fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
		fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
	}

	let library = unsafe { GetModuleHandleA(c"lua_shared.dll".as_ptr()) };
	if library.is_null() {
		return None;
	}
	let function = unsafe { GetProcAddress(library, name.as_ptr()) };
	(!function.is_null()).then_some(function)
}

/// Whether `con_timestamp` is enabled. `None` if we cannot tell.
///
/// # Safety
/// `lua` must be the state that is loading the module.
pub unsafe fn con_timestamp(lua: *mut c_void) -> Option<bool> {
	type LoadString = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
	type PCall = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int) -> c_int;
	type ToBoolean = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
	type SetTop = unsafe extern "C" fn(*mut c_void, c_int);

	// SAFETY: these are the signatures of the Lua 5.1 API
	unsafe {
		let load_string = mem::transmute::<*mut c_void, LoadString>(function(c"luaL_loadstring")?);
		let pcall = mem::transmute::<*mut c_void, PCall>(function(c"lua_pcall")?);
		let to_boolean = mem::transmute::<*mut c_void, ToBoolean>(function(c"lua_toboolean")?);
		let set_top = mem::transmute::<*mut c_void, SetTop>(function(c"lua_settop")?);

		let code = c"return GetConVar('con_timestamp'):GetBool()";
		let succeeded = load_string(lua, code.as_ptr()) == 0 && pcall(lua, 0, 1, 0) == 0;
		let value = to_boolean(lua, -1) != 0;
		// Pops the value, or the error message
		set_top(lua, -2);
		succeeded.then_some(value)
	}
}
