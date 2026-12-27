use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

fn parse_device(value: &str) -> Result<String, &'static str> {
    if value.trim().is_empty() {
        Err("device selector must not be empty or whitespace-only")
    } else {
        Ok(value.to_owned())
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "openblink",
    about = "Build & Blink CLI for OpenBlink devices over BLE",
    propagate_version = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Increase logging verbosity (-v info, -vv debug, -vvv trace).
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,
}

#[derive(Args, Debug)]
pub struct DiscoveryArgs {
    /// Maximum time in seconds to scan for devices.
    #[arg(long, default_value_t = 10)]
    timeout: u64,
}

impl DiscoveryArgs {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout)
    }
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Scan for nearby OpenBlink devices.
    Scan(DiscoveryArgs),

    /// Compile a Ruby file, transfer it to the device, and reLoad in one step.
    Blink {
        #[command(flatten)]
        discovery: DiscoveryArgs,
        /// Ruby source file to build and blink.
        file: PathBuf,
        /// Target device name, address, or ID (optional if only one device is found).
        #[arg(long, value_parser = parse_device)]
        device: Option<String>,
        /// Program slot to write (1 or 2).
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=2))]
        slot: u8,
        /// Disallow OP_EXT1/2/3 extended opcodes (mrbc --no-ext-ops).
        #[arg(long)]
        no_ext_ops: bool,
        /// Disable peephole optimizations (mrbc --no-optimize).
        #[arg(long)]
        no_optimize: bool,
    },

    /// Compile a Ruby file to .mrb without using BLE.
    Compile {
        /// Ruby source file to compile.
        file: PathBuf,
        /// Output path (defaults to the input file with a .mrb extension).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Disallow OP_EXT1/2/3 extended opcodes (mrbc --no-ext-ops).
        #[arg(long)]
        no_ext_ops: bool,
        /// Disable peephole optimizations (mrbc --no-optimize).
        #[arg(long)]
        no_optimize: bool,
    },

    /// Connect to a device and stream Console output until Ctrl-C.
    Console {
        #[command(flatten)]
        discovery: DiscoveryArgs,
        /// Target device name, address, or ID (optional if only one device is found).
        #[arg(long, value_parser = parse_device)]
        device: Option<String>,
    },

    /// Send a reset (R) command to the device.
    Reset {
        #[command(flatten)]
        discovery: DiscoveryArgs,
        /// Target device name, address, or ID (optional if only one device is found).
        #[arg(long, value_parser = parse_device)]
        device: Option<String>,
        /// Reset slot 1 or 2; omit to reboot the device.
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=2))]
        slot: Option<u8>,
    },

    /// Send a reLoad (L) command to the device.
    Reload {
        #[command(flatten)]
        discovery: DiscoveryArgs,
        /// Target device name, address, or ID (optional if only one device is found).
        #[arg(long, value_parser = parse_device)]
        device: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, FromArgMatches};

    #[test]
    fn ble_subcommands_default_to_ten_seconds_and_accept_zero() {
        for args in [
            &["scan"][..],
            &["blink", "input.rb"],
            &["console"],
            &["reset"],
            &["reload"],
        ] {
            for (flags, seconds) in [(&[][..], 10), (&["--timeout", "0"][..], 0)] {
                let matches = Cli::command()
                    .version(env!("CARGO_PKG_VERSION"))
                    .try_get_matches_from(
                        ["openblink"]
                            .into_iter()
                            .chain(args.iter().copied())
                            .chain(flags.iter().copied()),
                    )
                    .unwrap();
                let cli = Cli::from_arg_matches(&matches).unwrap();
                let discovery = match cli.command {
                    Command::Scan(discovery)
                    | Command::Blink { discovery, .. }
                    | Command::Console { discovery, .. }
                    | Command::Reset { discovery, .. }
                    | Command::Reload { discovery, .. } => discovery,
                    Command::Compile { .. } => panic!("expected a BLE subcommand"),
                };
                assert_eq!(discovery.timeout(), Duration::from_secs(seconds));
            }
        }
    }
}
