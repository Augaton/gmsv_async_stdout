//! Garry's Mod server module that moves console output out of the main thread.

#[cfg(target_os = "linux")]
mod crash;
mod hook;
mod log;
mod lua;
mod scan;
#[cfg(target_os = "linux")]
mod stdout;

use std::{
	error::Error,
	ffi::{c_int, c_void},
	io::Write,
	path::{Path, PathBuf},
	sync::{Mutex, MutexGuard},
	time::Duration,
};

/// How long the background threads let messages pile up after each write.
///
/// Waking up a thread that waits for the next message costs time on the main thread. While it
/// sleeps, messages only have to be queued.
const BATCH_INTERVAL: Duration = Duration::from_millis(10);

/// Fields drop in order: the engine must stop calling us before the log is closed.
#[derive(Default)]
struct Module {
	_hook: Option<hook::Hook>,
	_log: Option<log::Log>,
	#[cfg(target_os = "linux")]
	_stdout: Option<stdout::Forwarder>,
	#[cfg(target_os = "linux")]
	_crash: Option<crash::Handler>,
}

static MODULE: Mutex<Option<Module>> = Mutex::new(None);

/// Position of a launch option. Like the engine, ignores case.
fn find_option(args: &[String], name: &str) -> Option<usize> {
	args.iter().position(|arg| arg.eq_ignore_ascii_case(name))
}

/// The file the engine itself would write to, which it resolves from `garrysmod/`.
fn log_path(args: &[String]) -> PathBuf {
	let name = find_option(args, "-condebug_filename").and_then(|i| args.get(i + 1));
	Path::new("garrysmod").join(name.map_or("console.log", String::as_str))
}

/// Moves the writes to `console.log`, if the engine makes any.
fn load_log(module: &mut Module, lua: *mut c_void) -> Result<String, Box<dyn Error>> {
	let args: Vec<String> = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned()).collect();
	// `-rpt` implies `-condebug`
	if find_option(&args, "-condebug").or(find_option(&args, "-rpt")).is_none() {
		return Ok("no log file, as -condebug is not enabled".into());
	}

	// Looked up first, so that nothing has changed if this engine is not supported
	let target = hook::find_con_debug_log()?;
	let path = log_path(&args);
	// Only read here, as it is usually set in server.cfg
	let timestamps = unsafe { lua::con_timestamp(lua) }.unwrap_or(false);
	module._log = Some(log::Log::open(&path, timestamps).map_err(|err| format!("cannot open {}: {err}", path.display()))?);
	module._hook = Some(unsafe { hook::Hook::enable(target)? });
	Ok(format!("writing {} in the background", path.display()))
}

#[cfg(target_os = "linux")]
fn load_stdout(module: &mut Module) -> Result<String, Box<dyn Error>> {
	module._stdout = Some(stdout::Forwarder::start()?);
	module._crash = Some(crash::Handler::install());
	Ok("writing stdout in the background".into())
}

fn report(result: Result<String, Box<dyn Error>>) {
	let message = result.unwrap_or_else(|err| format!("ERROR: {err}"));
	// Not println!, which panics if stdout is closed
	writeln!(std::io::stdout(), "[async_stdout] {message}").ok();
}

fn lock_module() -> MutexGuard<'static, Option<Module>> {
	MODULE.lock().unwrap_or_else(|err| err.into_inner())
}

#[unsafe(no_mangle)]
pub extern "C-unwind" fn gmod13_open(lua: *mut c_void) -> c_int {
	// If it is loaded twice, the old hook and log must be gone before we set up new ones
	lock_module().take();

	let mut module = Module::default();
	report(load_log(&mut module, lua));
	#[cfg(target_os = "linux")]
	report(load_stdout(&mut module));
	*lock_module() = Some(module);
	0
}

/// Also called on map change, after which the module may be loaded again.
#[unsafe(no_mangle)]
pub extern "C-unwind" fn gmod13_close(_lua: *mut c_void) -> c_int {
	lock_module().take();
	0
}

#[cfg(test)]
mod tests {
	use super::*;

	fn args(line: &str) -> Vec<String> {
		line.split(' ').map(String::from).collect()
	}

	#[test]
	fn options() {
		let line = args("srcds -game garrysmod -ConDebug +map gm_flatgrass");
		assert_eq!(find_option(&line, "-condebug"), Some(3));
		assert_eq!(find_option(&line, "-rpt"), None);
	}

	#[test]
	fn log_paths() {
		let default = Path::new("garrysmod").join("console.log");
		assert_eq!(log_path(&args("srcds -condebug")), default);
		assert_eq!(log_path(&args("srcds -condebug_filename")), default);
		assert_eq!(
			log_path(&args("srcds -condebug_filename a.log")),
			Path::new("garrysmod").join("a.log")
		);
	}
}
