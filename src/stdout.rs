//! Forwards stdout from a background thread.
//!
//! The server also flushes stdout after every message, and has to wait for the terminal or the web
//! console behind it. Writing to a pipe that we empty ourselves is much faster.

use std::{
	fs::File,
	io::{self, PipeReader, Read, Write},
	os::fd::{AsFd, AsRawFd, OwnedFd},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	thread::{self, JoinHandle},
};

use crate::BATCH_INTERVAL;

/// How much output can be waiting before the server has to wait again. The most Linux allows by default.
const PIPE_SIZE: libc::c_int = 1024 * 1024;
const POLL_INTERVAL_MS: libc::c_int = 100;

/// Dropping it forwards the remaining output, then restores stdout.
pub struct Forwarder {
	stdout: OwnedFd,
	stop: Arc<AtomicBool>,
	thread: Option<JoinHandle<()>>,
}

fn replace_stdout(fd: impl AsFd) -> io::Result<()> {
	match unsafe { libc::dup2(fd.as_fd().as_raw_fd(), libc::STDOUT_FILENO) } {
		-1 => Err(io::Error::last_os_error()),
		_ => Ok(()),
	}
}

impl Forwarder {
	pub fn start() -> io::Result<Forwarder> {
		let stdout = io::stdout().as_fd().try_clone_to_owned()?;
		let out = File::from(stdout.try_clone()?);
		let (reader, writer) = io::pipe()?;
		// Only an optimisation, the default size works too
		unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETPIPE_SZ, PIPE_SIZE) };

		let stop = Arc::new(AtomicBool::new(false));
		let thread = thread::Builder::new().name("async_stdout".into()).spawn({
			let stop = stop.clone();
			move || forward(reader, out, &stop)
		})?;

		// From here on, Drop cleans up
		let forwarder = Forwarder {
			stdout,
			stop,
			thread: Some(thread),
		};
		replace_stdout(writer)?;
		Ok(forwarder)
	}
}

impl Drop for Forwarder {
	fn drop(&mut self) {
		replace_stdout(&self.stdout).ok();
		self.stop.store(true, Ordering::Release);
		if let Some(thread) = self.thread.take() {
			thread.join().ok();
		}
	}
}

/// Does not wait for the end of the pipe to stop: a child process of the server may keep it open.
fn forward(mut pipe: PipeReader, mut out: impl Write, stop: &AtomicBool) {
	let mut buffer = vec![0; 64 * 1024];
	loop {
		let stopping = stop.load(Ordering::Acquire);
		let mut poll = libc::pollfd {
			fd: pipe.as_raw_fd(),
			events: libc::POLLIN,
			revents: 0,
		};
		match unsafe { libc::poll(&mut poll, 1, if stopping { 0 } else { POLL_INTERVAL_MS }) } {
			0 if stopping => return,
			1.. => match pipe.read(&mut buffer) {
				Ok(0) => return,
				// Keep emptying the pipe even if nobody reads our output any more, or the server would freeze
				Ok(len) => {
					out.write_all(&buffer[..len]).ok();
					// A full buffer means that more is waiting
					if len < buffer.len() && !stopping {
						thread::sleep(BATCH_INTERVAL);
					}
				}
				Err(_) => {}
			},
			_ => {}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn forwards_everything_then_stops() {
		let (reader, mut writer) = io::pipe().unwrap();
		let (mut result, out) = io::pipe().unwrap();
		let stop = Arc::new(AtomicBool::new(false));
		let thread = thread::spawn({
			let stop = stop.clone();
			move || forward(reader, out, &stop)
		});

		writer.write_all(b"before\n").unwrap();
		writer.write_all(b"after\n").unwrap();
		stop.store(true, Ordering::Release);
		// `writer` is still open, as it would be in a child process
		thread.join().unwrap();

		let mut forwarded = String::new();
		result.read_to_string(&mut forwarded).unwrap();
		assert_eq!(forwarded, "before\nafter\n");
	}

	#[test]
	fn survives_a_closed_output() {
		struct Closed;
		impl Write for Closed {
			fn write(&mut self, _: &[u8]) -> io::Result<usize> {
				Err(io::ErrorKind::BrokenPipe.into())
			}
			fn flush(&mut self) -> io::Result<()> {
				Ok(())
			}
		}

		let (reader, mut writer) = io::pipe().unwrap();
		let thread = thread::spawn(move || forward(reader, Closed, &AtomicBool::new(false)));
		// More than the pipe can hold: would block forever if the thread had stopped
		writer.write_all(&vec![b'x'; 1024 * 1024]).unwrap();
		drop(writer);
		thread.join().unwrap();
	}
}
