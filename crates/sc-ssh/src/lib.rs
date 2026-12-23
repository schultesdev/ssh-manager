//! Runs the system OpenSSH client: launch modes, tunnels, askpass, agent.
//!
//! - [`launch`]: command lines for the three terminal launch modes.
//! - [`tunnel`]: supervised `ssh -N` processes with port forwardings.
//! - [`askpass`]: channel from `ssh` prompts (via `ssh-connect-helper`) to the GUI.
//! - [`agent`]: `ssh-add` wrapper.
//! - [`deploy`]: installs a public key on a host.
//! - [`supervise`] (Unix): the supervisor loop run by `ssh-connect-helper`.

pub mod agent;
pub mod askpass;
pub mod deploy;
pub mod launch;
#[cfg(unix)]
pub mod supervise;
pub mod tunnel;

mod exe;

pub use exe::{SshContext, SshError, find_helper, find_ssh, find_tool, validate_alias};

/// How long a supervisor gets for its SIGTERM/SIGKILL sequence before it is killed itself.
pub(crate) const SUPERVISOR_PATIENCE: std::time::Duration = std::time::Duration::from_secs(6);
