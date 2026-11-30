//! The command line.

use clap::{Args, Parser, Subcommand, ValueEnum};
use lightning_proto::MAX_SHARE_TTL_HOURS;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "lightning",
    version,
    about = "Lightning: P2P and cloud storage file transfer",
    long_about = "Lightning: P2P and cloud storage file transfer.\n\n\
        The CLI uses the same data directory as the desktop app. Commands that only look \
        (status, shares, devices, history) work while the app is running. \
        Commands that send, receive or pair need the directory to themselves: quit the app \
        first, or use the app for them."
)]
pub struct Cli {
    /// Data directory (default: the desktop app's)
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,

    /// Show more log output on stderr (-v info, -vv debug). Results go to stdout.
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Share files or folders over P2P until stopped (Ctrl+C stops sharing)
    Send(SendArgs),
    /// Upload files or folders to the configured cloud storage and print the link
    Archive {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Upload unencrypted, for the server's own download links (OpenList), instead of end-to-end encrypted
        #[arg(long)]
        plain: bool,
        /// Delete from cloud storage after this many hours (1 to 8784)
        #[arg(long, value_parser = ttl_hours())]
        ttl_hours: Option<u32>,
    },
    /// Download a Lightning link (`lightning://v2/...`)
    Recv {
        /// The link
        ticket: String,
        /// Folder to save into (default: the download folder from the settings)
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// Stop a share: its link stops working
    Revoke {
        /// The share's id (see `lightning shares`)
        share_id: uuid::Uuid,
    },
    /// List shares
    Shares {
        /// Only shares that are still active
        #[arg(long)]
        active: bool,
        #[arg(long)]
        json: bool,
    },
    /// List trusted devices
    Devices {
        #[arg(long)]
        json: bool,
    },
    /// List recent transfers
    History {
        /// How many
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=1000))]
        limit: u32,
        #[arg(long)]
        json: bool,
    },
    /// Pair with the desktop that showed an invite (Devices > Add Device in its app), or add
    /// the person who sent a People invite. The inviter must be running.
    #[command(alias = "join")]
    AddDevice {
        /// The invite link (`lightning://invite/v1/...`), alone or in the message it came in
        code: String,
    },
    /// Make an invite for another desktop of yours (or, with --person, for someone else) and
    /// wait until it is used. It works once, for 10 minutes, while this runs.
    Invite {
        /// Invite a person to your People instead of one of your own devices
        #[arg(long)]
        person: bool,
    },
    /// List People: who you have added, suggestions from past transfers, blocked people
    People {
        #[arg(long)]
        json: bool,
    },
    /// List direct sends: requests to this desktop, and what it sent
    Offers {
        #[arg(long)]
        json: bool,
    },
    /// Accept a request (see `lightning offers`) and download it
    Accept { offer_id: uuid::Uuid },
    /// Ignore a request: nothing is downloaded and the sender is not told
    Ignore { offer_id: uuid::Uuid },
    /// Send files straight to a trusted desktop
    SendTo {
        /// The device's id or exact name (see `lightning devices`)
        device: String,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Pair a phone (iPhone or Android) over the LAN bridge and print its pairing link
    #[command(alias = "pair-ios")]
    PairPhone(PairArgs),
    /// Run in the foreground: keep shares available and the LAN bridge up for phones
    Daemon {
        /// Pair a phone once the daemon is up, and print its pairing link
        #[arg(long, value_name = "NAME")]
        pair_phone: Option<String>,
        /// The kind of phone for --pair-phone
        #[arg(long, value_enum, default_value_t = PhonePlatform::Ios, requires = "pair_phone")]
        platform: PhonePlatform,
        /// Also watch this computer's clipboard and sync it with trusted devices
        #[arg(long)]
        clipboard: bool,
    },
    /// Show whether Lightning is running, this desktop's node id and what it holds
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct SendArgs {
    /// Files or folders to share
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
    #[command(flatten)]
    pub password: PasswordArgs,
    /// Stop sharing after this many hours (1 to 8784)
    #[arg(long, value_parser = ttl_hours())]
    pub ttl_hours: Option<u32>,
    /// Stop sharing after this many downloads
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    pub max_downloads: Option<u32>,
    /// Stop sharing after the first download
    #[arg(long, conflicts_with = "max_downloads")]
    pub burn: bool,
    /// Leave the share active when this command ends; the desktop app or `lightning daemon`
    /// serves it whenever they run, until it expires or is revoked
    #[arg(long)]
    pub keep: bool,
}

#[derive(Debug, Args)]
pub struct PasswordArgs {
    /// Password (visible to other users in the process list; prefer --password-stdin)
    #[arg(short, long, conflicts_with = "password_stdin")]
    pub password: Option<String>,
    /// Read the password from the first line of stdin
    #[arg(long)]
    pub password_stdin: bool,
}

#[derive(Debug, Args)]
pub struct PairArgs {
    /// A name for the phone, shown in the device list
    pub name: String,
    /// The kind of phone
    #[arg(long, value_enum, default_value_t = PhonePlatform::Ios)]
    pub platform: PhonePlatform,
    /// Same as --platform android (kept for scripts written for `pair-ios --android`)
    #[arg(long, hide = true, conflicts_with = "platform")]
    pub android: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PhonePlatform {
    Ios,
    Android,
}

fn ttl_hours() -> clap::builder::RangedI64ValueParser<u32> {
    clap::value_parser!(u32).range(1..=i64::from(MAX_SHARE_TTL_HOURS))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("lightning").chain(args.iter().copied()))
    }

    #[test]
    fn the_command_line_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn out_of_range_numbers_are_refused_before_anything_runs() {
        for args in [
            &["send", "a.txt", "--ttl-hours", "0"][..],
            &["send", "a.txt", "--ttl-hours", "-3"],
            &["send", "a.txt", "--ttl-hours", "99999999999"],
            &["send", "a.txt", "--max-downloads", "0"],
            &["send", "a.txt", "--burn", "--max-downloads", "2"],
            &["send", "a.txt", "--password", "x", "--password-stdin"],
            &["archive", "a.txt", "--ttl-hours", "0"],
            &["history", "--limit", "0"],
            &["daemon", "--platform", "android"],
        ] {
            assert!(parse(args).is_err(), "{args:?} must be refused");
        }
        let cli = parse(&[
            "send",
            "a.txt",
            "--ttl-hours",
            "8784",
            "--max-downloads",
            "3",
        ])
        .unwrap();
        let Command::Send(send) = cli.command else {
            panic!()
        };
        assert_eq!(send.ttl_hours, Some(8784));
        assert_eq!(send.max_downloads, Some(3));
        assert!(!send.keep);
    }

    #[test]
    fn pair_ios_still_works_as_an_alias() {
        let cli = parse(&["pair-ios", "Phone", "--android"]).unwrap();
        let Command::PairPhone(pair) = cli.command else {
            panic!()
        };
        assert!(pair.android);
        let cli = parse(&["pair-phone", "Phone", "--platform", "android"]).unwrap();
        let Command::PairPhone(pair) = cli.command else {
            panic!()
        };
        assert_eq!(pair.platform, PhonePlatform::Android);
        let cli = parse(&["--data-dir", "/x", "daemon", "--pair-phone", "P", "-v"]).unwrap();
        assert_eq!(cli.verbose, 1);
        assert!(matches!(
            cli.command,
            Command::Daemon {
                pair_phone: Some(_),
                platform: PhonePlatform::Ios,
                clipboard: false
            }
        ));
    }
}
