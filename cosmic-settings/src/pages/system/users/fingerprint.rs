// SPDX-License-Identifier: GPL-3.0-only

//! Fingerprint enrollment through fprintd's system D-Bus API.
//!
//! Every call passes an empty username, which fprintd resolves to the calling
//! user, so this module only ever manages the current user's fingerprints.

use futures::{SinkExt, StreamExt};
use zbus::OwnedObjectPath;
use zbus::proxy;

const ERROR_NO_ENROLLED_PRINTS: &str = "net.reactivated.Fprint.Error.NoEnrolledPrints";
const ERROR_NO_SUCH_DEVICE: &str = "net.reactivated.Fprint.Error.NoSuchDevice";
const ERROR_PERMISSION_DENIED: &str = "net.reactivated.Fprint.Error.PermissionDenied";
const ERROR_ALREADY_IN_USE: &str = "net.reactivated.Fprint.Error.AlreadyInUse";

#[proxy(
    interface = "net.reactivated.Fprint.Manager",
    default_service = "net.reactivated.Fprint",
    default_path = "/net/reactivated/Fprint/Manager"
)]
trait Manager {
    fn get_default_device(&self) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "net.reactivated.Fprint.Device",
    default_service = "net.reactivated.Fprint"
)]
trait Device {
    fn claim(&self, username: &str) -> zbus::Result<()>;

    fn release(&self) -> zbus::Result<()>;

    fn list_enrolled_fingers(&self, username: &str) -> zbus::Result<Vec<String>>;

    fn delete_enrolled_finger(&self, finger_name: &str) -> zbus::Result<()>;

    fn enroll_start(&self, finger_name: &str) -> zbus::Result<()>;

    fn enroll_stop(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn enroll_status(&self, result: String, done: bool) -> zbus::Result<()>;

    #[zbus(property, name = "num-enroll-stages")]
    fn num_enroll_stages(&self) -> zbus::Result<i32>;
}

/// A finger as fprintd names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Finger {
    RightIndex,
    LeftIndex,
    RightThumb,
    RightMiddle,
    RightRing,
    RightLittle,
    LeftThumb,
    LeftMiddle,
    LeftRing,
    LeftLittle,
}

impl Finger {
    /// All fingers, in the order offered for enrollment. The first is the default.
    pub const ALL: [Finger; 10] = [
        Finger::RightIndex,
        Finger::LeftIndex,
        Finger::RightThumb,
        Finger::LeftThumb,
        Finger::RightMiddle,
        Finger::LeftMiddle,
        Finger::RightRing,
        Finger::LeftRing,
        Finger::RightLittle,
        Finger::LeftLittle,
    ];

    pub fn fprintd_name(self) -> &'static str {
        match self {
            Finger::RightIndex => "right-index-finger",
            Finger::LeftIndex => "left-index-finger",
            Finger::RightThumb => "right-thumb",
            Finger::RightMiddle => "right-middle-finger",
            Finger::RightRing => "right-ring-finger",
            Finger::RightLittle => "right-little-finger",
            Finger::LeftThumb => "left-thumb",
            Finger::LeftMiddle => "left-middle-finger",
            Finger::LeftRing => "left-ring-finger",
            Finger::LeftLittle => "left-little-finger",
        }
    }

    pub fn from_fprintd_name(name: &str) -> Option<Finger> {
        Finger::ALL
            .into_iter()
            .find(|finger| finger.fprintd_name() == name)
    }

    pub fn label(self) -> String {
        match self {
            Finger::RightIndex => fl!("fingerprint-finger", "right-index"),
            Finger::LeftIndex => fl!("fingerprint-finger", "left-index"),
            Finger::RightThumb => fl!("fingerprint-finger", "right-thumb"),
            Finger::RightMiddle => fl!("fingerprint-finger", "right-middle"),
            Finger::RightRing => fl!("fingerprint-finger", "right-ring"),
            Finger::RightLittle => fl!("fingerprint-finger", "right-little"),
            Finger::LeftThumb => fl!("fingerprint-finger", "left-thumb"),
            Finger::LeftMiddle => fl!("fingerprint-finger", "left-middle"),
            Finger::LeftRing => fl!("fingerprint-finger", "left-ring"),
            Finger::LeftLittle => fl!("fingerprint-finger", "left-little"),
        }
    }
}

/// Why a scan needs to be repeated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryReason {
    RetryScan,
    SwipeTooShort,
    FingerNotCentered,
    RemoveAndRetry,
}

impl RetryReason {
    pub fn hint(self) -> String {
        match self {
            RetryReason::RetryScan => fl!("fingerprint-retry", "scan"),
            RetryReason::SwipeTooShort => fl!("fingerprint-retry", "swipe-too-short"),
            RetryReason::FingerNotCentered => fl!("fingerprint-retry", "not-centered"),
            RetryReason::RemoveAndRetry => fl!("fingerprint-retry", "remove-and-retry"),
        }
    }
}

/// Why enrollment stopped without completing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailReason {
    Failed,
    DataFull,
    Disconnected,
    Duplicate,
    PermissionDenied,
    InUse,
    Unknown,
}

impl FailReason {
    pub fn message(self) -> String {
        match self {
            FailReason::Failed => fl!("fingerprint-error", "failed"),
            FailReason::DataFull => fl!("fingerprint-error", "data-full"),
            FailReason::Disconnected => fl!("fingerprint-error", "disconnected"),
            FailReason::Duplicate => fl!("fingerprint-error", "duplicate"),
            FailReason::PermissionDenied => fl!("fingerprint-error", "permission-denied"),
            FailReason::InUse => fl!("fingerprint-error", "in-use"),
            FailReason::Unknown => fl!("fingerprint-error", "unknown"),
        }
    }
}

/// One `EnrollStatus` signal, as the UI should treat it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnrollEvent {
    StagePassed,
    Retry(RetryReason),
    Completed,
    Failed(FailReason),
    /// A status this version does not know and that does not end enrollment.
    Ignored,
}

/// Map an fprintd `EnrollStatus` result string to a UI event.
pub fn parse_enroll_status(result: &str, done: bool) -> EnrollEvent {
    match result {
        "enroll-completed" => EnrollEvent::Completed,
        "enroll-stage-passed" => EnrollEvent::StagePassed,
        "enroll-retry-scan" => EnrollEvent::Retry(RetryReason::RetryScan),
        "enroll-swipe-too-short" => EnrollEvent::Retry(RetryReason::SwipeTooShort),
        "enroll-finger-not-centered" => EnrollEvent::Retry(RetryReason::FingerNotCentered),
        "enroll-remove-and-retry" => EnrollEvent::Retry(RetryReason::RemoveAndRetry),
        "enroll-failed" => EnrollEvent::Failed(FailReason::Failed),
        "enroll-data-full" => EnrollEvent::Failed(FailReason::DataFull),
        "enroll-disconnected" => EnrollEvent::Failed(FailReason::Disconnected),
        "enroll-duplicate" => EnrollEvent::Failed(FailReason::Duplicate),
        "enroll-unknown-error" => EnrollEvent::Failed(FailReason::Unknown),
        _ if done => EnrollEvent::Failed(FailReason::Unknown),
        _ => EnrollEvent::Ignored,
    }
}

fn fail_reason_for_error(error: &zbus::Error) -> FailReason {
    match error {
        zbus::Error::MethodError(name, _, _) => match name.as_str() {
            ERROR_PERMISSION_DENIED => FailReason::PermissionDenied,
            ERROR_ALREADY_IN_USE => FailReason::InUse,
            ERROR_NO_SUCH_DEVICE => FailReason::Disconnected,
            _ => FailReason::Unknown,
        },
        _ => FailReason::Unknown,
    }
}

fn is_method_error(error: &zbus::Error, expected: &str) -> bool {
    matches!(error, zbus::Error::MethodError(name, _, _) if name.as_str() == expected)
}

/// The current user's fingerprint reader and enrolled fingers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fingerprints {
    pub enrolled: Vec<Finger>,
    pub num_stages: u32,
}

async fn default_device(conn: &zbus::Connection) -> zbus::Result<DeviceProxy<'static>> {
    let path = ManagerProxy::new(conn).await?.get_default_device().await?;
    DeviceProxy::builder(conn).path(path).build().await
}

/// Load the current user's fingerprints. `None` when fprintd or a reader is unavailable.
pub async fn load() -> Option<Fingerprints> {
    let conn = zbus::Connection::system().await.ok()?;
    let device = match default_device(&conn).await {
        Ok(device) => device,
        Err(why) => {
            if !is_method_error(&why, ERROR_NO_SUCH_DEVICE) {
                tracing::debug!(?why, "fingerprint reader unavailable");
            }
            return None;
        }
    };

    let num_stages = device.num_enroll_stages().await.unwrap_or(0).max(0) as u32;
    let enrolled = match device.list_enrolled_fingers("").await {
        Ok(names) => names
            .iter()
            .filter_map(|name| Finger::from_fprintd_name(name))
            .collect(),
        Err(why) if is_method_error(&why, ERROR_NO_ENROLLED_PRINTS) => Vec::new(),
        Err(why) => {
            tracing::warn!(?why, "failed to list enrolled fingerprints");
            Vec::new()
        }
    };

    Some(Fingerprints {
        enrolled,
        num_stages,
    })
}

/// Delete one of the current user's enrolled fingerprints.
pub async fn delete(finger: Finger) -> Result<(), FailReason> {
    let conn = zbus::Connection::system()
        .await
        .map_err(|_| FailReason::Unknown)?;
    let device = default_device(&conn)
        .await
        .map_err(|why| fail_reason_for_error(&why))?;
    device
        .claim("")
        .await
        .map_err(|why| fail_reason_for_error(&why))?;
    let result = device
        .delete_enrolled_finger(finger.fprintd_name())
        .await
        .map_err(|why| fail_reason_for_error(&why));
    if let Err(why) = device.release().await {
        tracing::warn!(?why, "failed to release fingerprint reader");
    }
    result
}

/// Progress reported by an enrollment task.
#[derive(Clone, Debug)]
pub enum EnrollProgress {
    /// The reader is claimed and scanning. `total` is the number of scans needed, or 0 if unknown.
    Started {
        total: u32,
    },
    Event(EnrollEvent),
    /// Enrollment could not start or the reader returned an error.
    Error(FailReason),
}

/// Enroll `finger` for the current user.
///
/// Returns a sender that cancels enrollment and a task that reports progress. The
/// task always stops enrollment and releases the reader before it ends, whether it
/// completes, fails or is cancelled.
pub fn enroll(
    finger: Finger,
) -> (
    tokio::sync::oneshot::Sender<()>,
    cosmic::Task<EnrollProgress>,
) {
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();

    let task = cosmic::Task::stream(cosmic::iced::stream::channel(
        8,
        move |mut emitter: futures::channel::mpsc::Sender<EnrollProgress>| async move {
            if let Err(reason) = run_enroll(finger, &mut emitter, cancel_rx).await {
                _ = emitter.send(EnrollProgress::Error(reason)).await;
            }
        },
    ));

    (cancel_tx, task)
}

async fn run_enroll(
    finger: Finger,
    emitter: &mut futures::channel::mpsc::Sender<EnrollProgress>,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), FailReason> {
    // fprintd ties a claim to the D-Bus sender, so one connection must claim,
    // enroll, stop and release.
    let conn = zbus::Connection::system()
        .await
        .map_err(|_| FailReason::Unknown)?;
    let device = default_device(&conn)
        .await
        .map_err(|why| fail_reason_for_error(&why))?;
    let total = device.num_enroll_stages().await.unwrap_or(0).max(0) as u32;

    device
        .claim("")
        .await
        .map_err(|why| fail_reason_for_error(&why))?;

    let result = enroll_claimed(&device, finger, total, emitter, &mut cancel_rx).await;

    if let Err(why) = device.release().await {
        tracing::warn!(?why, "failed to release fingerprint reader");
    }

    result
}

async fn enroll_claimed(
    device: &DeviceProxy<'static>,
    finger: Finger,
    total: u32,
    emitter: &mut futures::channel::mpsc::Sender<EnrollProgress>,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<(), FailReason> {
    // Subscribe before starting so no status is missed.
    let mut statuses = device
        .receive_enroll_status()
        .await
        .map_err(|why| fail_reason_for_error(&why))?;

    device
        .enroll_start(finger.fprintd_name())
        .await
        .map_err(|why| fail_reason_for_error(&why))?;

    _ = emitter.send(EnrollProgress::Started { total }).await;

    loop {
        tokio::select! {
            _ = &mut *cancel_rx => break,
            status = statuses.next() => {
                let Some(status) = status else {
                    _ = emitter.send(EnrollProgress::Event(EnrollEvent::Failed(FailReason::Disconnected))).await;
                    break;
                };
                let Ok(args) = status.args() else {
                    continue;
                };
                let event = parse_enroll_status(&args.result, args.done);
                let finished = args.done
                    || matches!(event, EnrollEvent::Completed | EnrollEvent::Failed(_));
                if !matches!(event, EnrollEvent::Ignored) {
                    _ = emitter.send(EnrollProgress::Event(event)).await;
                }
                if finished {
                    break;
                }
            }
        }
    }

    if let Err(why) = device.enroll_stop().await {
        tracing::debug!(?why, "failed to stop fingerprint enrollment");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finger_names_round_trip() {
        for finger in Finger::ALL {
            assert_eq!(
                Finger::from_fprintd_name(finger.fprintd_name()),
                Some(finger)
            );
        }
        assert_eq!(Finger::from_fprintd_name("any"), None);
        assert_eq!(Finger::from_fprintd_name("right-index"), None);
    }

    #[test]
    fn finger_names_match_fprintd() {
        let names: Vec<_> = Finger::ALL.iter().map(|f| f.fprintd_name()).collect();
        for expected in [
            "left-thumb",
            "left-index-finger",
            "left-middle-finger",
            "left-ring-finger",
            "left-little-finger",
            "right-thumb",
            "right-index-finger",
            "right-middle-finger",
            "right-ring-finger",
            "right-little-finger",
        ] {
            assert!(names.contains(&expected), "missing {expected}");
        }
        assert_eq!(Finger::ALL[0], Finger::RightIndex);
    }

    #[test]
    fn enroll_status_mapping() {
        assert_eq!(
            parse_enroll_status("enroll-stage-passed", false),
            EnrollEvent::StagePassed
        );
        assert_eq!(
            parse_enroll_status("enroll-completed", true),
            EnrollEvent::Completed
        );
        assert_eq!(
            parse_enroll_status("enroll-retry-scan", false),
            EnrollEvent::Retry(RetryReason::RetryScan)
        );
        assert_eq!(
            parse_enroll_status("enroll-swipe-too-short", false),
            EnrollEvent::Retry(RetryReason::SwipeTooShort)
        );
        assert_eq!(
            parse_enroll_status("enroll-finger-not-centered", false),
            EnrollEvent::Retry(RetryReason::FingerNotCentered)
        );
        assert_eq!(
            parse_enroll_status("enroll-remove-and-retry", false),
            EnrollEvent::Retry(RetryReason::RemoveAndRetry)
        );
        assert_eq!(
            parse_enroll_status("enroll-failed", true),
            EnrollEvent::Failed(FailReason::Failed)
        );
        assert_eq!(
            parse_enroll_status("enroll-data-full", true),
            EnrollEvent::Failed(FailReason::DataFull)
        );
        assert_eq!(
            parse_enroll_status("enroll-disconnected", true),
            EnrollEvent::Failed(FailReason::Disconnected)
        );
        assert_eq!(
            parse_enroll_status("enroll-unknown-error", true),
            EnrollEvent::Failed(FailReason::Unknown)
        );
        assert_eq!(
            parse_enroll_status("enroll-duplicate", true),
            EnrollEvent::Failed(FailReason::Duplicate)
        );
    }

    #[test]
    fn unknown_enroll_status() {
        assert_eq!(
            parse_enroll_status("enroll-something-new", false),
            EnrollEvent::Ignored
        );
        assert_eq!(
            parse_enroll_status("enroll-something-new", true),
            EnrollEvent::Failed(FailReason::Unknown)
        );
    }
}
