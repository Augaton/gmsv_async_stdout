# 🔌 gmsv_async_stdout

This is a Garry's Mod server module that moves console output out of the main thread, which improves performance for noisy servers. Nothing is hidden: the console and `console.log` keep working as usual.

This is an updated fork of [WilliamVenner/gmsv_async_stdout](https://github.com/WilliamVenner/gmsv_async_stdout), whose last release (2021) no longer works with current versions of Garry's Mod.

## 🤔 What?

Every time a message is printed, the server blocks the main thread until the message has been written and flushed. Every. Single. Message! There are two places it can be written to, and this module handles both from separate threads:

| | Linux | Windows |
|:---|:---:|:---:|
| `console.log`, if the server is started with `-condebug` | ✔️ | ✔️ |
| The console itself, whatever the startup options | ✔️ | ❌ |

Many server hosts use `-condebug` for their "Web Console" feature. Namely, TCAdmin is one server control panel that does this. Others (e.g. Pterodactyl) read the standard output instead.

**NOTE: On Windows, this module does nothing if `-condebug` is not enabled in your server startup parameters.**

## 😥 Drawbacks

If the server is killed (`kill -9`, or the "Kill" button of a control panel), the messages of the last 10 milliseconds or so may be missing. On Linux, they are still written when the server crashes. On Windows, a crash can also lose them.

With `con_timestamp 1`, the lines of `console.log` start with a shorter `[15:29:40]`. The date is in the line that the module writes when it is loaded. The setting is read at that moment, so set it in `server.cfg`.

## ⚡ Benchmarks

`lua_run local start = SysTime() for k = 1, 50000 do print(k) end print(SysTime() - start)`

Measured in December 2026 on a dedicated server, before and after loading the module in the same process. Medians of 15 runs over 3 processes.

CPU: AMD Ryzen 5 3600X, OS: Debian 13

| Server | `-condebug` | Before | After | Result |
|:---|:---:|:---:|:---:|:---:|
| Linux 64-bit (x86-64 branch) | ✔️ | 0.364 seconds | 0.142 seconds | ⚡ -61% |
| Linux 64-bit (x86-64 branch) | ❌ | 0.216 seconds | 0.136 seconds | ⚡ -37% |
| Linux 32-bit (public branch) | ✔️ | 0.389 seconds | 0.166 seconds | ⚡ -57% |
| Linux 32-bit (public branch) | ❌ | 0.231 seconds | 0.161 seconds | ⚡ -30% |

Windows has not been measured.

## 🧰 Installation

The module shouldn't be loaded until the first player joins as you won't get any performance benefit during server startup, really, and you'd probably rather want to see as many messages during a server crash as possible at this point. The script of step 3 takes care of that.

1. Go to the [releases](https://github.com/Augaton/gmsv_async_stdout/releases) page and download the right module for your server's operating system and branch.

If you don't know which one that is, run this in your server's console:

```lua
lua_run print("gmsv_async_stdout_"..(system.IsWindows()and"win"or system.IsLinux()and"linux"or"UNSUPPORTED")..(jit.arch=="x64"and"64"or(system.IsLinux()and""or"32"))..".dll")
```

The Linux modules need glibc 2.28 or later (Debian 10, Ubuntu 20.04 and later).

2. Drop the DLL file in `garrysmod/lua/bin/` (if the folder doesn't exist, create it)

If you try and upload the DLL file over FTP and it says access denied, it means your host doesn't let you upload DLL files and you need to ask them to install it themselves.

3. Download [async_stdout.lua](https://raw.githubusercontent.com/Augaton/gmsv_async_stdout/master/src/async_stdout.lua) and drop it in `garrysmod/lua/autorun/server/`

The console then says what the module is doing when the first player joins:

```
[async_stdout] writing garrysmod/console.log in the background
[async_stdout] writing stdout in the background
```

If it says `Con_DebugLog not found`, a Garry's Mod update has changed the function this module replaces. The server is not affected, but `console.log` is written by the main thread again until the module is updated.

## 🔧 Building

Install [Rust](https://rustup.rs), then:

```sh
cargo test
cargo build --release
```

Rename the library found in `target/release/` as shown in step 1. For a 32-bit server, add `--target i686-unknown-linux-gnu` or `--target i686-pc-windows-msvc` (after `rustup target add`).

The signatures used to find `Con_DebugLog` are in [src/hook.rs](src/hook.rs). Every week, [a workflow](.github/workflows/signatures.yml) checks that they still match the engine of the public, x86-64, network_test and dev branches.
