//! What each command does. Output goes to the writer it is given (stdout in `main`), so the
//! tests can read it; logs go to stderr.

use crate::args::{Command, PairArgs, PasswordArgs, PhonePlatform, SendArgs};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use lightning_core::{
    AppError, AppEvent, ErrorCode, LightningService, LocalView, PhonePairing, PhonePairingOutcome,
    ServiceOptions, ShortcutCredentials,
};
use lightning_proto::{
    ArchiveEncryption, DevicePlatform, IncomingState, OutgoingState, PairKind, PairedPeer,
    ShareMode, SharePolicy, ShareRecord, ShareStatus, TrustedDevice,
};
use std::future::Future;
use std::io::{BufRead, Write};
use std::time::Duration;
use uuid::Uuid;

/// How often `send` looks at its share while waiting.
const SHARE_POLL: Duration = Duration::from_millis(500);

/// What a command needs: a look at the data directory, or a service of its own.
pub enum Needs {
    /// Reads only; works next to a running app.
    View,
    /// Starts a service with these options; needs the data directory to itself.
    Service(ServiceOptions),
}

pub fn needs(command: &Command) -> Needs {
    // A command-line tool takes the proxy from its environment first.
    let one_shot = ServiceOptions {
        lan_bridge: false,
        system_clipboard: false,
        proxy_env_first: true,
    };
    match command {
        Command::Status { .. }
        | Command::Shares { .. }
        | Command::Devices { .. }
        | Command::History { .. }
        | Command::People { .. }
        | Command::Offers { .. } => Needs::View,
        // The pairing link names the bridge's port and certificate.
        Command::PairPhone(_) => Needs::Service(ServiceOptions {
            lan_bridge: true,
            ..one_shot
        }),
        Command::Daemon { clipboard, .. } => Needs::Service(ServiceOptions {
            lan_bridge: true,
            system_clipboard: *clipboard,
            ..one_shot
        }),
        _ => Needs::Service(one_shot),
    }
}

/// What to tell the user when the data directory is taken.
pub fn explain(err: &anyhow::Error) -> Option<&'static str> {
    (ErrorCode::of(err) == ErrorCode::AlreadyRunning).then_some(
        "Lightning is already running with this data directory (the desktop app or `lightning \
         daemon`). `status`, `shares`, `devices`, `history`, `people` and `offers` work \
         next to it; for everything else quit it first, or use --data-dir for a separate \
         identity.",
    )
}

// ---------------------------------------------------------------------------------------
// Commands that only look.

pub fn run_view(view: &LocalView, command: Command, out: &mut dyn Write) -> Result<()> {
    match command {
        Command::Status { json } => status(view, json, out),
        Command::Shares { active, json } => {
            let shares: Vec<_> = view
                .list_shares()?
                .into_iter()
                .filter(|s| !active || s.status == ShareStatus::Active)
                .collect();
            if json {
                return print_json(out, &shares);
            }
            if shares.is_empty() {
                writeln!(out, "No shares.")?;
            }
            for share in shares {
                writeln!(out, "{}", share_line(&share))?;
            }
            Ok(())
        }
        Command::Devices { json } => {
            let devices = view.list_devices()?;
            if json {
                return print_json(out, &devices);
            }
            if devices.is_empty() {
                writeln!(out, "No trusted devices.")?;
            }
            for device in devices {
                writeln!(out, "{}", device_line(&device))?;
            }
            Ok(())
        }
        Command::History { limit, json } => {
            let transfers = view.list_transfers(limit as usize)?;
            if json {
                return print_json(out, &transfers);
            }
            if transfers.is_empty() {
                writeln!(out, "No transfers yet.")?;
            }
            for t in transfers {
                let code = t
                    .error_code
                    .as_deref()
                    .map(|c| format!("  ({c})"))
                    .unwrap_or_default();
                writeln!(
                    out,
                    "{}  {:<7}  {:<12}  {}  {}{code}",
                    t.updated_at.format("%Y-%m-%d %H:%M"),
                    word(&t.direction),
                    word(&t.state),
                    human_bytes(t.total_bytes.max(t.bytes_done)),
                    t.name,
                )?;
            }
            Ok(())
        }
        Command::People { json } => {
            let contacts = view.list_contacts()?;
            if json {
                return print_json(out, &contacts);
            }
            if contacts.is_empty() {
                writeln!(out, "Nobody in People yet.")?;
            }
            for contact in contacts {
                writeln!(
                    out,
                    "{}  {:<9}  {:<8}  {}",
                    contact.id,
                    contact.state.as_str(),
                    word(&contact.platform),
                    contact.name
                )?;
            }
            Ok(())
        }
        Command::Offers { json } => {
            let incoming = view.list_incoming_offers()?;
            let outgoing = view.list_outgoing_offers()?;
            if json {
                return print_json(
                    out,
                    &serde_json::json!({ "incoming": incoming, "outgoing": outgoing }),
                );
            }
            if incoming.is_empty() && outgoing.is_empty() {
                writeln!(out, "No requests and no sends.")?;
            }
            for offer in incoming {
                writeln!(
                    out,
                    "{}  from {:<20}  {:<9}  {}  {}",
                    offer.id,
                    offer.shown_name,
                    offer.state.as_str(),
                    human_bytes(offer.summary.total_bytes),
                    offer.summary.name
                )?;
            }
            for offer in outgoing {
                writeln!(
                    out,
                    "{}  to   {:<20}  {:<9}  {}  {}",
                    offer.id,
                    offer.peer_name,
                    offer.state.as_str(),
                    human_bytes(offer.total_bytes),
                    offer.name
                )?;
            }
            Ok(())
        }
        _ => bail!("this command needs a running service"),
    }
}

fn status(view: &LocalView, json: bool, out: &mut dyn Write) -> Result<()> {
    let config = view.config();
    let shares = view.list_shares()?;
    let devices = view.list_devices()?;
    let active = shares
        .iter()
        .filter(|s| s.status == ShareStatus::Active)
        .count();
    let lingering = shares
        .iter()
        .filter(|s| s.cloud.as_ref().is_some_and(|o| o.cleanup.is_some()))
        .count();
    let phones = devices.iter().filter(|d| d.iroh_node_id.is_none()).count();
    let running = view.is_in_use();
    let node_id = view.node_id();
    if json {
        return print_json(
            out,
            &serde_json::json!({
                "running": running,
                "data_dir": view.data_dir(),
                "node_id": node_id,
                "device_name": config.device_name,
                "bridge": {
                    "enabled": config.bridge.enabled,
                    "port": config.bridge.port,
                    "tls": config.bridge.enable_tls,
                },
                "shares": { "total": shares.len(), "active": active, "openlist_copies_pending": lingering },
                "devices": { "total": devices.len(), "phones": phones },
                "openlist_configured": config.storage.is_configured()
                    || config.legacy_openlist.as_ref().is_some_and(|l| l.is_configured()),
            }),
        );
    }
    writeln!(
        out,
        "Lightning   : {}",
        if running {
            "running (the desktop app or `lightning daemon`)"
        } else {
            "not running"
        }
    )?;
    writeln!(out, "Data dir    : {}", view.data_dir().display())?;
    writeln!(
        out,
        "Node ID     : {}",
        node_id.as_deref().unwrap_or("none yet")
    )?;
    writeln!(out, "Device name : {}", config.device_name)?;
    if config.bridge.enabled {
        let scheme = if config.bridge.enable_tls {
            "https"
        } else {
            "http"
        };
        writeln!(
            out,
            "LAN bridge  : on, port {} ({scheme})",
            config.bridge.port
        )?;
    } else {
        writeln!(out, "LAN bridge  : off")?;
    }
    writeln!(
        out,
        "Shares      : {active} active, {} in total",
        shares.len()
    )?;
    writeln!(
        out,
        "Devices     : {} trusted ({} desktops, {phones} phones)",
        devices.len(),
        devices.len() - phones
    )?;
    if lingering > 0 {
        writeln!(
            out,
            "Cloud       : {lingering} stopped share(s) may still be downloadable; their remote \
             copies have not been deleted yet"
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Commands that need a service.

pub async fn run_service(
    svc: &LightningService,
    command: Command,
    out: &mut dyn Write,
    stdin: &mut dyn BufRead,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    match command {
        Command::Send(args) => send(svc, args, out, stdin, stop).await,
        Command::Archive {
            paths,
            plain,
            ttl_hours,
        } => {
            let encryption = if plain {
                ArchiveEncryption::PlainDirect
            } else {
                ArchiveEncryption::E2ee
            };
            let policy = SharePolicy {
                expires_at: expiry(ttl_hours)?,
                ..Default::default()
            };
            let share = svc.create_cloud_archive(paths, encryption, policy).await?;
            writeln!(out, "Uploaded to cloud storage.")?;
            writeln!(out, "Share ID : {}", share.id)?;
            writeln!(
                out,
                "Mode     : {}",
                if plain {
                    "plain (download link)"
                } else {
                    "end-to-end encrypted"
                }
            )?;
            writeln!(out, "Link     :\n{}", share.share_uri)?;
            let public = share.cloud.as_ref().is_some_and(|o| o.public_link);
            if !plain && !public {
                writeln!(
                    out,
                    "Note     : the storage did not sign a download address for this archive, so \
                     the link only works on devices set up with the same storage account."
                )?;
            }
            Ok(())
        }
        Command::Recv {
            ticket,
            out: dir,
            password,
        } => {
            let password = read_password(&password, stdin)?;
            let files = svc.receive_ticket(&ticket, password, dir).await?;
            writeln!(out, "Downloaded {} item(s):", files.len())?;
            for f in files {
                writeln!(out, "  {}", f.display())?;
            }
            Ok(())
        }
        Command::Revoke { share_id } => {
            if svc.revoke_share(share_id).await? {
                writeln!(out, "Stopped share {share_id}: its link no longer works.")?;
                Ok(())
            } else {
                bail!(AppError::new(
                    ErrorCode::ShareNotFound,
                    format!("no share {share_id}")
                ))
            }
        }
        Command::AddDevice { code } => {
            match svc.accept_invite(code.trim()).await? {
                PairedPeer::Device(device) => {
                    writeln!(out, "Paired with {} ({}).", device.name, device.id)?;
                    writeln!(
                        out,
                        "Both desktops now trust each other: files arrive without asking and \
                         the clipboard is shared (change it with the desktop app)."
                    )?;
                }
                PairedPeer::Person(contact) => {
                    writeln!(
                        out,
                        "Added {} to your People ({}).",
                        contact.name, contact.id
                    )?;
                }
            }
            Ok(())
        }
        Command::SendTo { device, paths } => {
            let devices = svc.list_devices()?;
            let device = find_device(&devices, &device)?;
            let offer = svc.send_to_device(device.id, paths).await?;
            let how = match offer.state {
                OutgoingState::Queued => "it is sent when the device is reachable",
                OutgoingState::Waiting => "it waits for the device's user to accept",
                _ => "it downloads in the background",
            };
            writeln!(out, "Offered {} to {}; {how}.", offer.name, device.name)?;
            writeln!(
                out,
                "Keep this running until it has arrived (Ctrl+C cancels the send)."
            )?;
            wait_for_offer(svc, offer.id, out, stop).await
        }
        Command::PairPhone(args) => {
            match pair_platform(&args) {
                // An iOS Shortcut cannot claim a code: it gets credentials at once.
                DevicePlatform::Ios => {
                    let credentials = svc.create_shortcut_credentials(args.name).await?;
                    print_shortcut_credentials(&credentials, out)?;
                }
                platform => {
                    // The code lives in this process: wait here until a phone claims it.
                    let mut events = svc.subscribe();
                    let pairing = svc.start_phone_pairing(args.name, platform).await?;
                    print_phone_pairing(&pairing, out)?;
                    writeln!(
                        out,
                        "Waiting for the phone (the code works once, for 10 minutes; Ctrl+C \
                         withdraws it)..."
                    )?;
                    out.flush()?;
                    tokio::pin!(stop);
                    loop {
                        tokio::select! {
                            () = &mut stop => {
                                svc.cancel_phone_pairing(pairing.pairing_id).await;
                                writeln!(out, "Withdrew the pairing code.")?;
                                return Ok(());
                            }
                            event = events.recv() => match event {
                                Ok(AppEvent::PhonePairing { pairing_id, outcome })
                                    if pairing_id == pairing.pairing_id =>
                                {
                                    match outcome {
                                        PhonePairingOutcome::Paired { device, .. } => writeln!(
                                            out,
                                            "Paired phone : {} ({})",
                                            device.name, device.id
                                        )?,
                                        other => writeln!(out, "Pairing ended: {other:?}")?,
                                    }
                                    break;
                                }
                                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                                Err(_) => break,
                            },
                        }
                    }
                }
            }
            writeln!(
                out,
                "The phone connects to this computer's LAN bridge: keep the desktop app or \
                 `lightning daemon` running for it."
            )?;
            Ok(())
        }
        Command::Daemon {
            pair_phone,
            platform,
            ..
        } => {
            writeln!(out, "Lightning daemon running")?;
            writeln!(out, "Node ID    : {}", svc.node_id())?;
            for line in bridge_banner(svc).await {
                writeln!(out, "{line}")?;
            }
            if let Some(name) = pair_phone {
                let platform = match platform {
                    PhonePlatform::Ios => DevicePlatform::Ios,
                    PhonePlatform::Android => DevicePlatform::Android,
                };
                if platform == DevicePlatform::Ios {
                    let credentials = svc.create_shortcut_credentials(name).await?;
                    print_shortcut_credentials(&credentials, out)?;
                } else {
                    // The daemon keeps running, so the code can be claimed while it does.
                    let pairing = svc.start_phone_pairing(name, platform).await?;
                    print_phone_pairing(&pairing, out)?;
                }
            }
            writeln!(out, "Press Ctrl+C to stop.")?;
            out.flush()?;
            stop.await;
            writeln!(out, "Stopping.")?;
            Ok(())
        }
        Command::Invite { person } => invite(svc, person, out, stop).await,
        Command::Accept { offer_id } => accept(svc, offer_id, out, stop).await,
        Command::Ignore { offer_id } => {
            let offer = svc.ignore_offer(offer_id)?;
            writeln!(
                out,
                "Ignored {} from {}. It can still be accepted until it expires.",
                offer.summary.name, offer.shown_name
            )?;
            Ok(())
        }
        Command::Status { .. }
        | Command::Shares { .. }
        | Command::Devices { .. }
        | Command::History { .. }
        | Command::People { .. }
        | Command::Offers { .. } => bail!("this command only reads the data directory"),
    }
}

/// Make an invite, print it, and wait for it to be used (or to expire, or `stop`, which
/// withdraws it). The invite lives in this process: the other side dials it.
async fn invite(
    svc: &LightningService,
    person: bool,
    out: &mut dyn Write,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let kind = if person {
        PairKind::Person
    } else {
        PairKind::Device
    };
    let mut events = svc.subscribe();
    let invite = svc.create_invite(kind)?;
    writeln!(out, "Invite   :\n{}", invite.uri)?;
    if let Ok(qr) = terminal_qr(&invite.uri) {
        writeln!(out, "{qr}")?;
    }
    let other_side = if person {
        "the other person: People > Add, and paste it"
    } else {
        "your other desktop: Devices > Add Device > paste an invite, or `lightning join`"
    };
    writeln!(
        out,
        "Give it to {other_side}. It works once, until {} (Ctrl+C withdraws it)...",
        invite.expires_at.format("%H:%M")
    )?;
    out.flush()?;
    let expired = tokio::time::sleep(
        (invite.expires_at - Utc::now())
            .to_std()
            .unwrap_or_default(),
    );
    tokio::pin!(stop, expired);
    loop {
        tokio::select! {
            () = &mut stop => {
                svc.cancel_invite(invite.id);
                writeln!(out, "Withdrew the invite.")?;
                return Ok(());
            }
            () = &mut expired => {
                svc.cancel_invite(invite.id);
                writeln!(out, "The invite expired unused.")?;
                return Ok(());
            }
            event = events.recv() => match event {
                Ok(AppEvent::InviteAccepted { invite_id, peer }) if invite_id == invite.id => {
                    match peer {
                        PairedPeer::Device(device) => {
                            writeln!(out, "Paired with {} ({}).", device.name, device.id)?
                        }
                        PairedPeer::Person(contact) => writeln!(
                            out,
                            "Added {} to your People ({}).",
                            contact.name, contact.id
                        )?,
                    }
                    return Ok(());
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => bail!("the service stopped"),
            },
        }
    }
}

/// Accept a request and wait for its download to end (or `stop`, which leaves it accepted:
/// the app or the daemon finishes it when it runs).
async fn accept(
    svc: &LightningService,
    offer_id: Uuid,
    out: &mut dyn Write,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let offer = svc.accept_offer(offer_id)?;
    writeln!(
        out,
        "Downloading {} ({}) from {}...",
        offer.summary.name,
        human_bytes(offer.summary.total_bytes),
        offer.shown_name
    )?;
    out.flush()?;
    tokio::pin!(stop);
    let mut poll = tokio::time::interval(SHARE_POLL);
    loop {
        tokio::select! {
            () = &mut stop => {
                writeln!(out, "Stopped waiting; the request stays accepted.")?;
                return Ok(());
            }
            _ = poll.tick() => {
                let Some(now) = svc
                    .list_incoming_offers()?
                    .into_iter()
                    .find(|o| o.id == offer_id)
                else {
                    bail!("the request is gone");
                };
                match now.state {
                    IncomingState::Accepted => continue,
                    IncomingState::Completed => {
                        match &now.local_path {
                            Some(path) => writeln!(out, "Saved to {}", path.display())?,
                            None => writeln!(out, "Received.")?,
                        }
                        return Ok(());
                    }
                    other => {
                        let code = now.error_code.as_deref().unwrap_or(other.as_str());
                        bail!("the download did not complete: {code}");
                    }
                }
            }
        }
    }
}

async fn send(
    svc: &LightningService,
    args: SendArgs,
    out: &mut dyn Write,
    stdin: &mut dyn BufRead,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let password_hash = match read_password(&args.password, stdin)? {
        Some(pw) => Some(LightningService::hash_share_password(pw).await?),
        None => None,
    };
    let policy = SharePolicy {
        expires_at: expiry(args.ttl_hours)?,
        max_downloads: args.max_downloads,
        password_hash,
        burn_after_read: args.burn,
    };
    // Ctrl+C while a large folder is still being imported cancels the import. The share
    // record is written only after the import, with no wait after it, so a cancelled
    // import leaves no share behind.
    tokio::pin!(stop);
    let share = tokio::select! {
        biased;
        () = &mut stop => {
            writeln!(out, "Cancelled before sharing started: nothing was shared.")?;
            return Ok(());
        }
        share = svc.create_p2p_share(args.paths, ShareMode::P2pSeeding, policy) => share?,
    };
    writeln!(out, "Sharing {}", share.name)?;
    writeln!(out, "Share ID : {}", share.id)?;
    writeln!(
        out,
        "Files    : {} ({})",
        share.file_count,
        human_bytes(share.total_bytes)
    )?;
    writeln!(out, "Link     :\n{}", share.share_uri)?;
    if args.keep {
        writeln!(
            out,
            "Waiting for receivers. The share stays active when this ends (--keep): the \
             desktop app or `lightning daemon` serves it while they run. Stop it with \
             `lightning revoke {}`.",
            share.id
        )?;
    } else {
        writeln!(out, "Waiting for receivers. Ctrl+C stops sharing.")?;
    }
    out.flush()?;
    wait_for_share(svc, share.id, args.keep, out, stop).await
}

/// Wait until the share ends by itself (expired, download limit used up and the last
/// download delivered, stopped from elsewhere) or `stop` fires; then, unless `keep`, revoke it so the link is dead for good.
/// Before this, Ctrl+C left the share active and the next start of the app served it again.
async fn wait_for_share(
    svc: &LightningService,
    share_id: Uuid,
    keep: bool,
    out: &mut dyn Write,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    tokio::pin!(stop);
    let mut poll = tokio::time::interval(SHARE_POLL);
    loop {
        tokio::select! {
            () = &mut stop => break,
            _ = poll.tick() => {
                let share = svc.list_shares()?.into_iter().find(|s| s.id == share_id);
                match share {
                    Some(share) if share.status == ShareStatus::Active => continue,
                    // Used up, and the download that used it up is still on its way: this
                    // process is what serves it.
                    Some(share)
                        if share.status == ShareStatus::Completed
                            && svc.is_share_serving(share_id)? =>
                    {
                        continue
                    }
                    Some(share) => {
                        writeln!(
                            out,
                            "The share ended ({}) after {} download(s).",
                            word(&share.status),
                            share.downloads
                        )?;
                        return Ok(());
                    }
                    None => {
                        writeln!(out, "The share is gone.")?;
                        return Ok(());
                    }
                }
            }
        }
    }
    if keep {
        writeln!(
            out,
            "Left the share active (--keep). Stop it with `lightning revoke {share_id}`."
        )?;
    } else {
        svc.revoke_share(share_id).await?;
        writeln!(out, "Stopped sharing: the link no longer works.")?;
    }
    Ok(())
}

/// Wait until a direct send has ended (delivered, refused, cancelled, expired), or until
/// `stop`, which cancels it.
async fn wait_for_offer(
    svc: &LightningService,
    offer_id: Uuid,
    out: &mut dyn Write,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    tokio::pin!(stop);
    let mut poll = tokio::time::interval(SHARE_POLL);
    loop {
        tokio::select! {
            () = &mut stop => break,
            _ = poll.tick() => {
                let offer = svc.list_outgoing_offers()?.into_iter().find(|o| o.id == offer_id);
                match offer {
                    Some(offer) if !offer.state.is_final() => continue,
                    Some(offer) => {
                        writeln!(out, "The send ended: {}.", offer.state.as_str())?;
                        return Ok(());
                    }
                    None => {
                        writeln!(out, "The send is gone.")?;
                        return Ok(());
                    }
                }
            }
        }
    }
    // Stopped. A send that ended meanwhile (it may have been delivered a moment ago) is left
    // as it ended.
    match svc.cancel_offer(offer_id).await {
        Ok(_) => writeln!(
            out,
            "Cancelled the send: the device can no longer fetch it."
        )?,
        Err(err) if ErrorCode::of(&err) == ErrorCode::OfferNotFound => {
            writeln!(out, "The send had already ended.")?
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

fn expiry(ttl_hours: Option<u32>) -> Result<Option<chrono::DateTime<Utc>>> {
    ttl_hours
        .map(|h| SharePolicy::expiry_in_hours(h, Utc::now()).map_err(AppError::from))
        .transpose()
        .map_err(Into::into)
}

fn read_password(args: &PasswordArgs, stdin: &mut dyn BufRead) -> Result<Option<String>> {
    if !args.password_stdin {
        return Ok(args.password.clone());
    }
    let mut line = String::new();
    stdin
        .read_line(&mut line)
        .context("could not read the password from stdin")?;
    let password = line.trim_end_matches(['\r', '\n']).to_owned();
    if password.is_empty() {
        bail!(AppError::new(
            ErrorCode::InvalidInput,
            "no password on stdin"
        ));
    }
    Ok(Some(password))
}

fn pair_platform(args: &PairArgs) -> DevicePlatform {
    if args.android || args.platform == PhonePlatform::Android {
        DevicePlatform::Android
    } else {
        DevicePlatform::Ios
    }
}

/// A device by id, or by exact name when that is unambiguous.
fn find_device<'a>(devices: &'a [TrustedDevice], wanted: &str) -> Result<&'a TrustedDevice> {
    if let Ok(id) = wanted.parse::<Uuid>() {
        if let Some(device) = devices.iter().find(|d| d.id == id) {
            return Ok(device);
        }
    }
    let named: Vec<_> = devices.iter().filter(|d| d.name == wanted).collect();
    match named.as_slice() {
        [one] => Ok(one),
        [] => bail!(AppError::new(
            ErrorCode::DeviceNotFound,
            format!("no trusted device called {wanted:?} (see `lightning devices`)")
        )),
        _ => bail!(AppError::new(
            ErrorCode::InvalidInput,
            format!("more than one device is called {wanted:?}; use its id")
        )),
    }
}

/// Where phones reach the bridge, as they would type it.
async fn bridge_banner(svc: &LightningService) -> Vec<String> {
    let Some(port) = svc.bridge_port().await else {
        return vec!["LAN bridge : off (turned off in the settings, or it could not start)".into()];
    };
    let (tls, fingerprint) = svc.bridge_tls_info().await;
    let scheme = if tls { "https" } else { "http" };
    let addresses = lightning_core::lan::lan_ipv4_addresses();
    let mut lines = Vec::new();
    if addresses.is_empty() {
        lines.push(format!(
            "LAN bridge : port {port} ({scheme}); no LAN address found, is this computer on Wi-Fi?"
        ));
    }
    for ip in addresses {
        lines.push(format!("LAN bridge : {scheme}://{ip}:{port}"));
    }
    if let Some(fp) = fingerprint {
        lines.push(format!("TLS cert   : {fp}"));
    }
    lines
}

/// A one-time pairing code for a phone's browser: its links and the QR of the first.
fn print_phone_pairing(pairing: &PhonePairing, out: &mut dyn Write) -> Result<()> {
    for link in &pairing.pair_links {
        writeln!(out, "Pair link    : {}", link.url)?;
    }
    // The first is the `.local` name: the origin the iPhone's Home Screen icon opens.
    if let Some(first) = pairing.pair_links.first() {
        writeln!(out, "Scan on the phone (same Wi-Fi):")?;
        writeln!(out, "{}", terminal_qr(&first.url)?)?;
    }
    if pairing.pair_links.len() > 1 {
        writeln!(
            out,
            "If the phone cannot open {}, use an IP link instead (a certificate warning every time).",
            pairing.local_host_hint
        )?;
    }
    if let Some(fp) = &pairing.tls_certificate_sha256 {
        writeln!(
            out,
            "Certificate  : {fp} (SHA-256, as the phone shows it for the IP links)"
        )?;
    }
    if let Some(fp) = &pairing.tls_fingerprint {
        writeln!(out, "TLS key      : {fp} (SHA-256 of the public key)")?;
    }
    writeln!(
        out,
        "Valid until  : {} (one phone, once)",
        pairing.expires_at.format("%H:%M")
    )?;
    Ok(())
}

/// What an iOS Shortcut needs, shown once.
fn print_shortcut_credentials(info: &ShortcutCredentials, out: &mut dyn Write) -> Result<()> {
    writeln!(
        out,
        "Paired phone : {} ({})",
        info.device.name, info.device.id
    )?;
    for address in &info.addresses {
        writeln!(out, "LAN address  : {address}")?;
    }
    if let Some(fp) = &info.tls_certificate_sha256 {
        writeln!(out, "Certificate  : {fp} (SHA-256)")?;
    }
    writeln!(out, "Bearer token : {} (TLS only)", info.bearer_token)?;
    writeln!(out, "Device key   : {}", info.device_key_hex)?;
    writeln!(
        out,
        "Save the token and key in the iOS Shortcut now; they are not shown again."
    )?;
    Ok(())
}

fn terminal_qr(text: &str) -> Result<String> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::new(text.as_bytes())?;
    Ok(code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

fn share_line(share: &ShareRecord) -> String {
    let limit = share
        .policy
        .effective_max_downloads()
        .map(|max| format!("{}/{max}", share.downloads))
        .unwrap_or_else(|| share.downloads.to_string());
    let expiry = share
        .policy
        .expires_at
        .map(|at| format!("  until {}", at.format("%Y-%m-%d %H:%M")))
        .unwrap_or_default();
    format!(
        "{}  {:<9}  {:<17}  {} downloads  {}{expiry}",
        share.id,
        word(&share.status),
        word(&share.mode),
        limit,
        share.name
    )
}

fn device_line(device: &TrustedDevice) -> String {
    let mut options = Vec::new();
    if device.auto_accept_files {
        options.push("accepts files");
    }
    if device.sync_clipboard {
        options.push("clipboard sync");
    }
    format!(
        "{}  {:<8}  {}{}",
        device.id,
        word(&device.platform),
        device.name,
        if options.is_empty() {
            String::new()
        } else {
            format!("  ({})", options.join(", "))
        }
    )
}

/// A serde enum as its snake_case name.
fn word(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn print_json(out: &mut dyn Write, value: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Cli;
    use clap::Parser;
    use lightning_core::AppConfig;
    use lightning_net::{DiscoveryConfig, MemoryLookup, SecretKey, StoreConfig};
    use lightning_storage::StateDb;
    use std::sync::Arc;

    fn parse(args: &[&str]) -> Command {
        Cli::try_parse_from(std::iter::once("lightning").chain(args.iter().copied()))
            .unwrap()
            .command
    }

    /// A service on `dir` that reaches nothing beyond this process.
    async fn service(dir: &std::path::Path, lookup: &MemoryLookup) -> Arc<LightningService> {
        let mut config = AppConfig::default();
        config.bridge.enabled = false;
        config.device_name = "CLI test".into();
        config.download_dir = dir.join("downloads");
        config.save(dir).unwrap();
        let svc = LightningService::start_with_options(
            dir.to_path_buf(),
            config,
            StateDb::open(dir.join("lightning.db")).unwrap(),
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
        .await
        .unwrap();
        lookup.add_endpoint_info(svc.p2p().endpoint_addr());
        svc
    }

    /// Runs a command and presses Ctrl+C as soon as a share is active.
    async fn run(svc: &LightningService, args: &[&str], stdin: &str) -> Result<String> {
        let mut out = Vec::new();
        run_service(
            svc,
            parse(args),
            &mut out,
            &mut stdin.as_bytes(),
            once_sharing(svc),
        )
        .await?;
        Ok(String::from_utf8(out).unwrap())
    }

    async fn once_sharing(svc: &LightningService) {
        while !svc
            .list_shares()
            .unwrap()
            .iter()
            .any(|s| s.status == ShareStatus::Active)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn view(dir: &std::path::Path, args: &[&str]) -> String {
        let mut out = Vec::new();
        run_view(&LocalView::open(dir).unwrap(), parse(args), &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn only_commands_that_look_skip_the_service() {
        for args in [
            &["status"][..],
            &["shares"],
            &["devices"],
            &["history"],
            &["people"],
            &["offers"],
        ] {
            assert!(matches!(needs(&parse(args)), Needs::View), "{args:?}");
        }
        let Needs::Service(daemon) = needs(&parse(&["daemon"])) else {
            panic!()
        };
        assert!(daemon.lan_bridge && !daemon.system_clipboard);
        let Needs::Service(send) = needs(&parse(&["send", "x"])) else {
            panic!()
        };
        assert!(
            !send.lan_bridge && !send.system_clipboard,
            "one-shot commands stay quiet"
        );
        let Needs::Service(daemon) = needs(&parse(&["daemon", "--clipboard"])) else {
            panic!()
        };
        assert!(daemon.system_clipboard);
    }

    #[test]
    fn a_taken_data_dir_gets_a_clear_message() {
        let taken: anyhow::Error =
            AppError::new(ErrorCode::AlreadyRunning, "already running").into();
        assert!(explain(&taken).unwrap().contains("quit it first"));
        assert!(explain(&anyhow::anyhow!("other")).is_none());
    }

    /// Ctrl+C on `send` stops the share for good, and says so.
    #[tokio::test]
    async fn stopping_send_revokes_the_share() {
        let dir = tempfile::tempdir().unwrap();
        let lookup = MemoryLookup::new();
        let svc = service(dir.path(), &lookup).await;
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();

        let out = run(&svc, &["send", file.to_str().unwrap()], "")
            .await
            .unwrap();
        assert!(
            out.contains("Stopped sharing: the link no longer works."),
            "{out}"
        );
        let shares = svc.list_shares().unwrap();
        assert_eq!(shares.len(), 1);
        assert_eq!(shares[0].status, ShareStatus::Revoked);

        // With --keep it stays active, and the output says how to stop it.
        let out = run(&svc, &["send", "--keep", file.to_str().unwrap()], "")
            .await
            .unwrap();
        assert!(out.contains("lightning revoke"), "{out}");
        let kept = svc
            .list_shares()
            .unwrap()
            .into_iter()
            .filter(|s| s.status == ShareStatus::Active)
            .count();
        assert_eq!(kept, 1);
        svc.shutdown().await;
    }

    /// Ctrl+C before the import has finished cancels it, and no share is left behind.
    #[tokio::test]
    async fn stopping_send_during_the_import_shares_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let lookup = MemoryLookup::new();
        let svc = service(dir.path(), &lookup).await;
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();

        let mut out = Vec::new();
        let mut no_input: &[u8] = b"";
        run_service(
            &svc,
            parse(&["send", file.to_str().unwrap()]),
            &mut out,
            &mut no_input,
            std::future::ready(()),
        )
        .await
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("nothing was shared"), "{out}");
        assert!(svc.list_shares().unwrap().is_empty());
        svc.shutdown().await;
    }

    /// `send` ends by itself when its share does, here because it was stopped elsewhere.
    #[tokio::test]
    async fn send_finishes_when_the_share_ends() {
        let dir = tempfile::tempdir().unwrap();
        let lookup = MemoryLookup::new();
        let svc = service(dir.path(), &lookup).await;
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();

        let stopper = {
            let svc = svc.clone();
            async move {
                loop {
                    let active = svc.list_shares().unwrap();
                    if let Some(share) = active.first() {
                        svc.revoke_share(share.id).await.unwrap();
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        };
        let mut out = Vec::new();
        let mut no_input: &[u8] = b"";
        let sending = run_service(
            &svc,
            parse(&["send", file.to_str().unwrap()]),
            &mut out,
            &mut no_input,
            std::future::pending(),
        );
        let (sent, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(sending, stopper)
        })
        .await
        .expect("send returned once its share ended");
        sent.unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("The share ended (revoked)"), "{out}");
        svc.shutdown().await;
    }

    /// `send --burn` keeps serving after the one download has been authorised (the share is
    /// used up from that moment) and ends once that download has been delivered.
    #[tokio::test]
    async fn send_burn_waits_for_the_download_to_be_delivered() {
        let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let lookup = MemoryLookup::new();
        let svc = service(dir.path(), &lookup).await;
        let receiver = service(other.path(), &lookup).await;
        let file = dir.path().join("once.txt");
        std::fs::write(&file, b"read me once").unwrap();

        let done = std::sync::atomic::AtomicBool::new(false);
        let mut out = Vec::new();
        let mut no_input: &[u8] = b"";
        let sending = async {
            let sent = run_service(
                &svc,
                parse(&["send", "--burn", file.to_str().unwrap()]),
                &mut out,
                &mut no_input,
                std::future::pending(),
            )
            .await;
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            sent
        };
        let receiving = async {
            once_sharing(&svc).await;
            let share = svc.list_shares().unwrap().remove(0);
            // Authorised, not fetched yet: the share is used up and still being served.
            let answer = receiver
                .p2p()
                .send_control_to_node(
                    &svc.node_id(),
                    &lightning_proto::ControlMessage::AuthorizeShare {
                        share_id: share.id,
                        password: None,
                        requester: None,
                    },
                )
                .await
                .unwrap();
            assert!(matches!(
                answer,
                lightning_proto::ControlMessage::AuthorizeResponse { allowed: true, .. }
            ));
            tokio::time::sleep(SHARE_POLL * 3).await;
            assert!(
                !done.load(std::sync::atomic::Ordering::SeqCst),
                "send quit under a running download"
            );
            receiver
                .receive_ticket(&share.share_uri, None, None)
                .await
                .unwrap()
        };
        let (sent, paths) = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(sending, receiving)
        })
        .await
        .expect("send ends once the download is delivered");
        sent.unwrap();
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"read me once");
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("The share ended (completed) after 1 download(s)."),
            "{out}"
        );
        svc.shutdown().await;
        receiver.shutdown().await;
    }

    /// Output that a test can read while the command is still running.
    #[derive(Clone, Default)]
    struct Shared(Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Shared {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// `invite --person` on one desktop, `join` on the other with the whole message, then a
    /// send to that person shows as a request (`offers`) that `accept` downloads.
    #[tokio::test]
    async fn invite_join_offers_and_accept() {
        let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let lookup = MemoryLookup::new();
        let anna = service(d1.path(), &lookup).await;
        let bob = service(d2.path(), &lookup).await;

        let printed = Shared::default();
        let inviting = {
            let mut out = printed.clone();
            let anna = anna.clone();
            async move {
                let mut no_input: &[u8] = b"";
                run_service(
                    &anna,
                    parse(&["invite", "--person"]),
                    &mut out,
                    &mut no_input,
                    std::future::pending(),
                )
                .await
            }
        };
        let joining = async {
            let uri = loop {
                if let Some(line) = printed
                    .text()
                    .lines()
                    .find(|l| l.starts_with("lightning://invite/"))
                {
                    break line.to_owned();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            let mut out = Vec::new();
            let mut no_input: &[u8] = b"";
            let message = format!("join me: {uri} (10 min)");
            run_service(
                &bob,
                parse(&["join", &message]),
                &mut out,
                &mut no_input,
                std::future::pending(),
            )
            .await
            .unwrap();
            String::from_utf8(out).unwrap()
        };
        let (invited, joined) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(inviting, joining)
        })
        .await
        .expect("the invite is used");
        invited.unwrap();
        assert!(
            printed.text().contains("Added CLI test to your People"),
            "{}",
            printed.text()
        );
        assert!(joined.contains("to your People"), "{joined}");
        assert!(view(d2.path(), &["people"]).contains("accepted"));

        let file = d1.path().join("notes.txt");
        std::fs::write(&file, b"for bob").unwrap();
        let bob_on_anna = anna.list_contacts().unwrap().remove(0);
        anna.send_to_contact(bob_on_anna.id, vec![file])
            .await
            .unwrap();
        let request = loop {
            if let Some(request) = bob.list_incoming_offers().unwrap().into_iter().next() {
                break request;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(view(d2.path(), &["offers"]).contains("from"));
        let mut out = Vec::new();
        let mut no_input: &[u8] = b"";
        tokio::time::timeout(
            Duration::from_secs(20),
            run_service(
                &bob,
                parse(&["accept", &request.id.to_string()]),
                &mut out,
                &mut no_input,
                std::future::pending(),
            ),
        )
        .await
        .expect("the download ends")
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Saved to"), "{out}");
        assert_eq!(
            std::fs::read(d2.path().join("downloads/notes.txt")).unwrap(),
            b"for bob"
        );
        anna.shutdown().await;
        bob.shutdown().await;
    }

    #[tokio::test]
    async fn the_password_comes_from_stdin_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let lookup = MemoryLookup::new();
        let svc = service(dir.path(), &lookup).await;
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();

        run(
            &svc,
            &["send", "--password-stdin", "--keep", file.to_str().unwrap()],
            "s3cret\n",
        )
        .await
        .unwrap();
        let share = &svc.list_shares().unwrap()[0];
        let hash = share.policy.password_hash.as_deref().unwrap();
        assert!(lightning_crypto::verify_password("s3cret", hash));

        let err = run(
            &svc,
            &["send", "--password-stdin", file.to_str().unwrap()],
            "",
        )
        .await
        .unwrap_err();
        assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidInput);
        svc.shutdown().await;
    }

    /// The read-only commands work on a data directory a service holds, and change nothing.
    #[tokio::test]
    async fn looking_works_next_to_a_running_service() {
        let dir = tempfile::tempdir().unwrap();
        let lookup = MemoryLookup::new();
        let svc = service(dir.path(), &lookup).await;
        let file = dir.path().join("report.txt");
        std::fs::write(&file, b"hello").unwrap();
        run(&svc, &["send", "--keep", file.to_str().unwrap()], "")
            .await
            .unwrap();
        let config_before = std::fs::read(dir.path().join("config.toml")).unwrap();

        let shares = view(dir.path(), &["shares"]);
        assert!(
            shares.contains("report.txt") && shares.contains("active"),
            "{shares}"
        );
        let json: Vec<serde_json::Value> =
            serde_json::from_str(&view(dir.path(), &["shares", "--json"])).unwrap();
        assert_eq!(json.len(), 1);
        let status = view(dir.path(), &["status"]);
        assert!(status.contains("1 active, 1 in total"), "{status}");
        let status: serde_json::Value =
            serde_json::from_str(&view(dir.path(), &["status", "--json"])).unwrap();
        assert_eq!(status["shares"]["active"], 1);
        assert_eq!(status["device_name"], "CLI test");
        assert!(view(dir.path(), &["devices"]).contains("No trusted devices."));
        assert_eq!(
            std::fs::read(dir.path().join("config.toml")).unwrap(),
            config_before
        );
        svc.shutdown().await;
    }

    /// Two desktops: `add-device` with an invite pairs them, and `send-to` delivers a file.
    #[tokio::test]
    async fn add_device_and_send_to_reach_another_desktop() {
        let lookup = MemoryLookup::new();
        let a_dir = tempfile::tempdir().unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let a = service(a_dir.path(), &lookup).await;
        let b = service(b_dir.path(), &lookup).await;

        let invite = b.create_invite(lightning_proto::PairKind::Device).unwrap();
        let out = run(&a, &["add-device", &invite.uri], "").await.unwrap();
        assert!(out.contains("Paired with"), "{out}");
        let b_on_a = a.list_devices().unwrap().remove(0);
        let a_on_b = b.list_devices().unwrap().remove(0);
        b.update_device_options(a_on_b.id, true, false).unwrap();

        let file = a_dir.path().join("for-b.txt");
        std::fs::write(&file, b"payload").unwrap();
        let received = b_dir.path().join("downloads/for-b.txt");
        let mut out = Vec::new();
        let mut no_input: &[u8] = b"";
        let arrived = {
            let received = received.clone();
            async move {
                while !received.exists() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        };
        tokio::time::timeout(
            Duration::from_secs(30),
            run_service(
                &a,
                parse(&["send-to", &b_on_a.id.to_string(), file.to_str().unwrap()]),
                &mut out,
                &mut no_input,
                arrived,
            ),
        )
        .await
        .expect("delivered")
        .unwrap();
        assert_eq!(std::fs::read(&received).unwrap(), b"payload");

        let err = run(&a, &["send-to", "Nobody", file.to_str().unwrap()], "")
            .await
            .unwrap_err();
        assert_eq!(ErrorCode::of(&err), ErrorCode::DeviceNotFound);
        a.shutdown().await;
        b.shutdown().await;
    }

    /// What a pairing prints: a link and QR a phone can open, and for an iPhone the
    /// credentials the Shortcut needs.
    #[test]
    fn pairing_prints_a_usable_link() {
        let pairing = PhonePairing {
            pairing_id: Uuid::nil(),
            device_id: None,
            expires_at: Utc::now(),
            bridge_port: 53318,
            tls_enabled: true,
            tls_fingerprint: Some("FP".into()),
            tls_certificate_sha256: Some("CERT".into()),
            desktop_id: "0123456789abcdef".into(),
            local_host_hint: "desk.local".into(),
            pair_links: vec![
                lightning_core::PairLink {
                    address: "https://desk.local:53318".into(),
                    url: "https://desk.local:53318/#pair=CODE&id=0123456789abcdef".into(),
                    qr_svg: String::new(),
                },
                lightning_core::PairLink {
                    address: "https://192.168.1.2:53318".into(),
                    url: "https://192.168.1.2:53318/#pair=CODE&id=0123456789abcdef".into(),
                    qr_svg: String::new(),
                },
            ],
        };
        let mut out = Vec::new();
        print_phone_pairing(&pairing, &mut out).unwrap();
        let android = String::from_utf8(out).unwrap();
        assert!(android.contains("Pair link    : https://desk.local:53318/#pair=CODE"));
        assert!(android.contains("Pair link    : https://192.168.1.2:53318/#pair=CODE"));
        assert!(
            android.find("desk.local:53318").unwrap() < android.find("192.168.1.2").unwrap(),
            "the .local link first"
        );
        assert!(android.contains("If the phone cannot open desk.local"));
        assert!(android.contains('█'), "a terminal QR code");
        assert!(!android.contains("Bearer token"));

        let credentials = ShortcutCredentials {
            device: TrustedDevice {
                id: Uuid::nil(),
                name: "Phone".into(),
                platform: DevicePlatform::Ios,
                iroh_node_id: None,
                bridge_token_hash: None,
                bridge_key_hex: None,
                auto_accept_files: true,
                sync_clipboard: true,
                last_seen_at: None,
                created_at: Utc::now(),
            },
            bearer_token: "TOKEN".into(),
            device_key_hex: "KEY".into(),
            bridge_port: 53318,
            tls_enabled: true,
            tls_fingerprint: Some("FP".into()),
            tls_certificate_sha256: None,
            desktop_id: "0123456789abcdef".into(),
            local_host_hint: "desk.local".into(),
            addresses: vec!["https://192.168.1.2:53318".into()],
            setup_code: String::new(),
            setup_qr_svg: String::new(),
        };
        let mut out = Vec::new();
        print_shortcut_credentials(&credentials, &mut out).unwrap();
        let ios = String::from_utf8(out).unwrap();
        assert!(ios.contains("Bearer token : TOKEN") && ios.contains("Device key   : KEY"));

        let args = |platform, android| PairArgs {
            name: "P".into(),
            platform,
            android,
        };
        assert_eq!(
            pair_platform(&args(PhonePlatform::Ios, true)),
            DevicePlatform::Android
        );
        assert_eq!(
            pair_platform(&args(PhonePlatform::Android, false)),
            DevicePlatform::Android
        );
        assert_eq!(
            pair_platform(&args(PhonePlatform::Ios, false)),
            DevicePlatform::Ios
        );
    }

    #[test]
    fn numbers_and_names_print_readably() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(word(&ShareStatus::Revoked), "revoked");
        assert!(terminal_qr("https://192.168.1.2:53318/#token=x")
            .unwrap()
            .contains('█'));
    }
}
