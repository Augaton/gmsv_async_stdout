//! Finds a function in the engine from the bytes it starts with.

/// Address of the only match of `signature`: hexadecimal bytes separated by spaces, `?` for any byte.
///
/// Returns `None` if there are several matches, as we could not tell which one is right.
pub fn find_unique(code: &[u8], signature: &str) -> Option<*const u8> {
	let signature: Vec<Option<u8>> = signature.split(' ').map(|byte| u8::from_str_radix(byte, 16).ok()).collect();
	let mut matches = code.windows(signature.len()).filter(|window| {
		window
			.iter()
			.zip(&signature)
			.all(|(byte, expected)| expected.is_none_or(|expected| expected == *byte))
	});

	let found = matches.next()?.as_ptr();
	matches.next().is_none().then_some(found)
}

/// Executable code of the engine loaded in this process.
#[cfg(target_os = "linux")]
pub fn engine_code() -> Option<&'static [u8]> {
	use libc::{PF_X, PT_LOAD, dl_iterate_phdr, dl_phdr_info};
	use std::{
		ffi::{CStr, c_int, c_void},
		slice,
	};

	unsafe extern "C" fn callback(info: *mut dl_phdr_info, _size: usize, result: *mut c_void) -> c_int {
		// SAFETY: the loader passes a valid entry, and `result` is the local variable below
		let (info, result) = unsafe { (&*info, &mut *result.cast::<Option<&'static [u8]>>()) };
		if info.dlpi_name.is_null() {
			return 0;
		}

		let path = unsafe { CStr::from_ptr(info.dlpi_name) }.to_bytes();
		if !path.ends_with(b"/engine_srv.so") && !path.ends_with(b"/engine.so") {
			return 0;
		}

		let segments = unsafe { slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
		// Not always the first segment, depending on the linker
		*result = segments
			.iter()
			.find(|segment| segment.p_type == PT_LOAD && segment.p_flags & PF_X != 0)
			.map(|code| unsafe { slice::from_raw_parts((info.dlpi_addr + code.p_vaddr) as *const u8, code.p_memsz as usize) });
		1
	}

	let mut result: Option<&'static [u8]> = None;
	unsafe { dl_iterate_phdr(Some(callback), (&raw mut result).cast()) };
	result
}

/// Executable code of the engine loaded in this process.
#[cfg(windows)]
pub fn engine_code() -> Option<&'static [u8]> {
	use std::{ffi::c_char, slice};

	#[link(name = "kernel32")]
	unsafe extern "system" {
		fn GetModuleHandleA(name: *const c_char) -> *const u8;
	}

	unsafe {
		let base = GetModuleHandleA(c"engine.dll".as_ptr());
		if base.is_null() {
			return None;
		}

		// SAFETY: the loader has already validated these headers, whose offsets are the same in 32 and 64-bit
		let field = |offset: usize| base.add(offset).cast::<u32>().read_unaligned() as usize;
		let optional_header = field(0x3C) + 24;
		let (size_of_code, base_of_code) = (field(optional_header + 4), field(optional_header + 20));
		Some(slice::from_raw_parts(base.add(base_of_code), size_of_code))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn unique_match() {
		// The partial match on the first 0x55 must not hide the real one
		let code = [0x00, 0x55, 0x55, 0x8B, 0xAA, 0xE8, 0x00];
		assert_eq!(find_unique(&code, "55 8B ? E8"), Some(&raw const code[2]));
	}

	#[test]
	fn no_match() {
		assert_eq!(find_unique(&[0x55, 0x8B], "55 8C"), None);
		assert_eq!(find_unique(&[0x55], "55 8B"), None);
	}

	#[test]
	fn ambiguous_match() {
		assert_eq!(find_unique(&[0x55, 0x01, 0x55, 0x02], "55 ?"), None);
	}
}
