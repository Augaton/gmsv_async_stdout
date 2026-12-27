//! Replaces the engine's `Con_DebugLog`, which appends a message to `console.log` and flushes it.

use std::{
	error::Error,
	ffi::{CStr, c_char},
	mem,
};

use detour::TypedDetour;

use crate::{log, scan};

/// `void Con_DebugLog(const char *fmt, ...)`
///
/// The engine only calls it as `Con_DebugLog("%s", message)`, in every known version, so there is
/// no need for variadic arguments.
type ConDebugLog = unsafe extern "C" fn(fmt: *const c_char, message: *const c_char);

/// Start of `Con_DebugLog`, for each version of the engine.
///
/// Addresses, jump distances and stack sizes are wildcards. The `signatures` workflow checks them
/// every week with the public, x86-64, network_test and dev branches.
const SIGNATURES: &[&str] = match (cfg!(windows), cfg!(target_pointer_width = "64")) {
	(false, false) => LINUX_32,
	(false, true) => LINUX_64,
	(true, false) => WINDOWS_32,
	(true, true) => WINDOWS_64,
};

#[rustfmt::skip]
const LINUX_32: &[&str] = &[
	"55 89 E5 57 56 53 81 EC ? ? 00 00 65 A1 14 00 00 00 89 45 E4 31 C0 8B 5D 08 E8 ? ? ? ? 89 04 24 E8 ? ? ? ? 85 C0 89 C6 0F 84",
	// dev
	"55 89 E5 57 56 53 E8 ? ? ? ? 81 C3 ? ? ? ? 81 EC ? ? 00 00 E8 ? ? ? ? 83 EC 0C 50 E8 ? ? ? ? 83 C4 10 85 C0 0F 84 ? ? ? ? 8D BD ? ? ? ? 89 C6 8D 45 0C 50 FF 75 08 68 00 10 00 00",
];

#[rustfmt::skip]
const LINUX_64: &[&str] = &[
	// x86-64
	"55 48 89 E5 41 57 41 56 41 55 41 54 53 48 81 EC ? ? 00 00 84 C0 48 89 B5 ? ? ? ? 48 89 95 ? ? ? ? 48 89 8D ? ? ? ? 4C 89 85 ? ? ? ? 4C 89 8D ? ? ? ? 74 ? 0F 29 85 ? ? ? ? 0F 29 8D ? ? ? ? 0F 29 95 ? ? ? ? 0F 29 5D ? 0F 29 65 ? 0F 29 6D ? 0F 29 75 ? 0F 29 7D ? 64 48 8B 04 25 28 00 00 00 48 89 85 ? ? ? ? 31 C0 49 89 FD E8 ? ? ? ? 48 89 C7 E8 ? ? ? ? 48 85 C0",
	// dev
	"55 48 89 E5 41 57 41 56 41 55 41 54 49 89 FC 53 48 81 EC ? ? 00 00 84 C0 48 89 B5 ? ? ? ? 48 89 95 ? ? ? ? 48 89 8D ? ? ? ? 4C 89 85 ? ? ? ? 4C 89 8D ? ? ? ? 74 ? 0F 29 85 ? ? ? ? 0F 29 8D ? ? ? ? 0F 29 95 ? ? ? ? 0F 29 5D ? 0F 29 65 ? 0F 29 6D ? 0F 29 75 ? 0F 29 7D ? E8 ? ? ? ? 48 89 C7 E8 ? ? ? ? 48 85 C0",
];

const WINDOWS_32: &[&str] = &["55 8B EC B8 ? ? 00 00 E8 ? ? ? ? 56 57 E8 ? ? ? ? 8B F8 8B 37 85 F6 75"];

#[rustfmt::skip]
const WINDOWS_64: &[&str] = &[
	"48 89 4C 24 08 48 89 54 24 10 4C 89 44 24 18 4C 89 4C 24 20 53 57 B8 ? ? 00 00 E8 ? ? ? ? 48 2B E0 E8 ? ? ? ? 48 8B D8 48 8B 38 48 85 FF 75",
	// x86-64
	"48 89 4C 24 08 48 89 54 24 10 4C 89 44 24 18 4C 89 4C 24 20 53 57 B8 ? ? 00 00 E8 ? ? ? ? 48 2B E0 48 8B 05 ? ? ? ? 48 33 C4 48 89 84 24 ? ? ? ? E8 ? ? ? ? 48 8B D8 48 8B 38 48 85 FF 75",
];

fn find(code: &[u8], signatures: &[&str]) -> Option<*const u8> {
	signatures.iter().find_map(|signature| scan::find_unique(code, signature))
}

pub fn find_con_debug_log() -> Result<ConDebugLog, Box<dyn Error>> {
	let code = scan::engine_code().ok_or("the engine is not loaded")?;
	let address = find(code, SIGNATURES).ok_or("Con_DebugLog not found, this version of Garry's Mod is not supported yet")?;
	// SAFETY: the signature identifies this function
	Ok(unsafe { mem::transmute::<*const u8, ConDebugLog>(address) })
}

/// Dropping it restores the original function.
pub struct Hook(#[expect(dead_code, reason = "held for its Drop")] TypedDetour<ConDebugLog>);

impl Hook {
	/// # Safety
	/// `target` must be a function with this signature, that no other thread is entering.
	pub unsafe fn enable(target: ConDebugLog) -> detour::Result<Hook> {
		let detour = unsafe { TypedDetour::<ConDebugLog>::new(target, con_debug_log as ConDebugLog)? };
		unsafe { detour.enable()? };
		Ok(Hook(detour))
	}
}

unsafe extern "C" fn con_debug_log(_fmt: *const c_char, message: *const c_char) {
	if !message.is_null() {
		log::push(unsafe { CStr::from_ptr(message) }.to_bytes());
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::{ffi::CString, fs, hint::black_box, thread};

	#[test]
	fn signatures_are_well_formed() {
		for signature in [LINUX_32, LINUX_64, WINDOWS_32, WINDOWS_64].concat() {
			assert!(signature.split(' ').count() >= 8);
			for byte in signature.split(' ') {
				assert!(byte == "?" || (byte.len() == 2 && u8::from_str_radix(byte, 16).is_ok()), "{byte:?}");
			}
		}
	}

	/// Checks engine files of any platform, without running them.
	#[test]
	#[ignore = "needs engine files, see .github/workflows/signatures.yml"]
	fn signatures_match_engine_files() {
		let paths = std::env::var_os("ENGINES").expect("ENGINES must be a list of engine files");
		let mut unsupported = Vec::new();
		for path in std::env::split_paths(&paths) {
			let file = fs::read(&path).unwrap();
			let signatures = match file[..5] {
				[0x7F, b'E', b'L', b'F', 1] => LINUX_32,
				[0x7F, b'E', b'L', b'F', 2] => LINUX_64,
				_ => {
					let pe_header = u32::from_le_bytes(file[0x3C..0x40].try_into().unwrap()) as usize;
					match file[pe_header..pe_header + 6] {
						[b'P', b'E', 0, 0, 0x4C, 0x01] => WINDOWS_32,
						[b'P', b'E', 0, 0, 0x64, 0x86] => WINDOWS_64,
						_ => panic!("{} is not an engine file", path.display()),
					}
				}
			};
			if find(&file, signatures).is_none() {
				unsupported.push(path);
			}
		}
		assert!(unsupported.is_empty(), "Con_DebugLog not found in {unsupported:#?}");
	}

	#[inline(never)]
	unsafe extern "C" fn engine_function(fmt: *const c_char, message: *const c_char) {
		black_box((fmt, message));
	}

	fn print(message: &CStr) {
		unsafe { black_box(engine_function as ConDebugLog)(c"%s".as_ptr(), message.as_ptr()) }
	}

	/// Whole path: hooked function, queue, file. Twice, since a map change reloads the module.
	#[test]
	fn hooked_messages_reach_the_file() {
		let path = std::env::temp_dir().join(format!("gmsv_async_stdout_{}.log", std::process::id()));
		let long = "x".repeat(10_000); // used to overflow a 4096-byte buffer

		for _ in 0..2 {
			fs::remove_file(&path).ok();
			let log = log::Log::open(&path, false).unwrap();
			let hook = unsafe { Hook::enable(engine_function).unwrap() };

			(0..1000).for_each(|i| print(&CString::new(format!("{i}\n")).unwrap()));
			print(&CString::new(long.as_str()).unwrap());
			print(c"");
			thread::spawn(|| print(c"\nother thread\n")).join().unwrap();

			drop(hook);
			print(c"not hooked");
			drop(log);

			let mut written = fs::read_to_string(&path).unwrap();
			if cfg!(windows) {
				assert_eq!(written.matches('\n').count(), written.matches("\r\n").count());
				written = written.replace("\r\n", "\n");
			}
			let (header, rest) = written.split_once('\n').unwrap();
			let (messages, footer) = rest.trim_end().rsplit_once('\n').unwrap();
			assert!(header.starts_with("====== gmsv_async_stdout "));
			assert!(footer.starts_with("====== gmsv_async_stdout closed "));

			let numbers: String = (0..1000).map(|i| format!("{i}\n")).collect();
			assert!(messages == format!("{numbers}{long}\nother thread"), "log content differs");
		}
		fs::remove_file(&path).ok();
	}
}
