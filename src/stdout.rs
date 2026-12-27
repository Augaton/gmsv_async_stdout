//! Forwards stdout from a background thread.
//!
//! The server also flushes stdout after every message, and has to wait for the terminal or the web
//! console behind it. Writing to a pipe that we empty ourselves is much faster.

use std::{
	fs::File,
	io::{self, PipeReader, PipeWriter, Read, Write},
	os::fd::{AsFd, AsRawFd, OwnedFd},
	thread::{self, JoinHandle},
	time::Duration,
};

use crate::BATCH_INTERVAL;

/// How much output can be waiting before the server has to wait again. The most Linux allows by default.
const PIPE_SIZE: libc::c_int = 1024 * 1024;

/// How long to wait for a non-blocking stdout that takes nothing more, before losing output.
const MAX_STALL: Duration = Duration::from_secs(1);

/// Dropping it forwards the remaining output, then restores stdout.
pub struct Forwarder {
	stdout: OwnedFd,
	/// Closed to tell the thread to stop
	stop: Option<PipeWriter>,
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

		let (stopped, stop) = io::pipe()?;
		let thread = thread::Builder::new()
			.name("async_stdout".into())
			.spawn(move || forward(reader, out, stopped))?;

		// From here on, Drop cleans up
		let forwarder = Forwarder {
			stdout,
			stop: Some(stop),
			thread: Some(thread),
		};
		replace_stdout(writer)?;
		Ok(forwarder)
	}
}

impl Drop for Forwarder {
	fn drop(&mut self) {
		replace_stdout(&self.stdout).ok();
		self.stop.take();
		if let Some(thread) = self.thread.take() {
			thread.join().ok();
		}
	}
}

/// Like `Write::write_all`, but also waits when `out` is non-blocking and full.
///
/// `stuck` is set once `out` has taken nothing for `MAX_STALL`. There is no more waiting until it
/// takes something again, or the server would have to wait too.
fn write_all(out: &mut (impl Write + AsFd), mut bytes: &[u8], stuck: &mut bool) -> io::Result<()> {
	while !bytes.is_empty() {
		match out.write(bytes) {
			Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
			Ok(len) => {
				bytes = &bytes[len..];
				*stuck = false;
			}
			Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
			Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
				let mut poll = libc::pollfd {
					fd: out.as_fd().as_raw_fd(),
					events: libc::POLLOUT,
					revents: 0,
				};
				let timeout = if *stuck { 0 } else { MAX_STALL.as_millis() as libc::c_int };
				if unsafe { libc::poll(&mut poll, 1, timeout) } == 0 {
					*stuck = true;
					return Err(err);
				}
			}
			Err(err) => return Err(err),
		}
	}
	Ok(())
}

/// Forwards `pipe` until the other end of `stopped` is closed, then what is left.
///
/// Does not wait for the end of the pipe to stop: a child process of the server may keep it open.
fn forward(mut pipe: PipeReader, mut out: impl Write + AsFd, stopped: PipeReader) {
	let mut buffer = vec![0; 64 * 1024];
	let mut stuck = false;
	loop {
		let mut polls = [&pipe, &stopped].map(|pipe| libc::pollfd {
			fd: pipe.as_raw_fd(),
			events: libc::POLLIN,
			revents: 0,
		});
		if unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, -1) } < 0 {
			continue;
		}
		let [output, stopping] = polls.map(|poll| poll.revents != 0);
		if !output {
			// Only `stopped` is left: everything has been forwarded
			return;
		}

		match pipe.read(&mut buffer) {
			Ok(0) => return,
			// Keep emptying the pipe even if nobody reads our output any more, or the server would freeze
			Ok(len) => {
				write_all(&mut out, &buffer[..len], &mut stuck).ok();
				// A full buffer means that more is waiting
				if len < buffer.len() && !stopping {
					thread::sleep(BATCH_INTERVAL);
				}
			}
			Err(_) => {}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::time::Instant;

	#[test]
	fn forwards_everything_then_stops() {
		let (reader, mut writer) = io::pipe().unwrap();
		let (mut result, out) = io::pipe().unwrap();
		let (stopped, stop) = io::pipe().unwrap();
		let thread = thread::spawn(move || forward(reader, out, stopped));

		writer.write_all(b"before\n").unwrap();
		writer.write_all(b"after\n").unwrap();
		drop(stop);
		// `writer` is still open, as it would be in a child process
		thread.join().unwrap();

		let mut forwarded = String::new();
		result.read_to_string(&mut forwarded).unwrap();
		assert_eq!(forwarded, "before\nafter\n");
	}

	/// Forwards 1 MB, more than the pipes can hold, to `out`.
	fn forward_1_mb(out: PipeWriter) {
		let (reader, mut writer) = io::pipe().unwrap();
		let (stopped, _stop) = io::pipe().unwrap();
		let thread = thread::spawn(move || forward(reader, out, stopped));
		// Would block forever if the thread had stopped
		writer.write_all(&vec![b'x'; 1024 * 1024]).unwrap();
		drop(writer);
		thread.join().unwrap();
	}

	fn non_blocking_pipe() -> (PipeReader, PipeWriter) {
		let (reader, writer) = io::pipe().unwrap();
		assert_eq!(unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }, 0);
		(reader, writer)
	}

	#[test]
	fn survives_a_closed_output() {
		let (result, out) = io::pipe().unwrap();
		drop(result);
		forward_1_mb(out);
	}

	#[test]
	fn loses_nothing_if_stdout_is_non_blocking() {
		let (mut result, out) = non_blocking_pipe();
		let thread = thread::spawn(move || forward_1_mb(out));
		// Slower than the server
		thread::sleep(Duration::from_millis(50));
		let mut forwarded = Vec::new();
		result.read_to_end(&mut forwarded).unwrap();
		thread.join().unwrap();
		assert_eq!(forwarded.len(), 1024 * 1024);
	}

	#[test]
	fn waits_again_once_the_output_is_no_longer_stuck() {
		let (mut result, mut out) = non_blocking_pipe();
		let bytes = vec![b'x'; 1024 * 1024];
		let mut stuck = false;
		assert!(write_all(&mut out, &bytes, &mut stuck).is_err());
		assert!(stuck);

		// Makes some room
		result.read_exact(&mut [0; 16 * 1024]).unwrap();
		let reader = thread::spawn(move || result.read_to_end(&mut Vec::new()).unwrap());
		assert!(write_all(&mut out, &bytes, &mut stuck).is_ok());
		assert!(!stuck);
		drop(out);
		assert!(reader.join().unwrap() > bytes.len());
	}

	#[test]
	fn survives_a_non_blocking_output_that_is_stuck() {
		let (_result, out) = non_blocking_pipe();
		let start = Instant::now();
		forward_1_mb(out);
		// It must not wait again for each part of the output
		assert!(start.elapsed() < MAX_STALL * 3);
	}
}
