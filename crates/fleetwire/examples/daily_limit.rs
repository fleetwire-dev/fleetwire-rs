//! Shows a daily spending limit refusing a paid call, against a mock Fleet API on a loopback port.
//!
//! No Tesla account, no token and no outside connection are needed:
//!
//! ```text
//! cargo run --example daily_limit
//! ```
//!
//! The real `Client` sends through a `fleetwire_cost::DailyLimitGuard` whose limit leaves room for
//! two billed requests a day ($0.002 each). The third billed request of the day is refused before
//! it is sent, and the mock server's own record shows that it never arrived. The total is then
//! saved to a ledger file and read back by a new guard, as a second run of a program would, and
//! that guard refuses too. The process exits non-zero if any claim does not hold, so it can be
//! run as a check (the public repository's CI does).
//!
//! The token is an unsigned, made-up JWT and the VIN is a placeholder. The mock server is
//! `fleetwire-testkit`, the same one the crate's tests use. The prices are the request types' own
//! values, not a live tariff.

use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fleetwire::api::vehicles::{DataEndpoint, GetVehicle, GetVehicleData};
use fleetwire::{Client, Error, Refreshed, TokenManager, TokenRefresher};
use fleetwire_cost::{
    DailyLimitGuard, DayKey, GuardError, LimitError, Microdollars, load_ledger, save_ledger,
};
use fleetwire_testkit::matchers::{method, path};
use fleetwire_testkit::{Mock, MockServer, Request, ResponseTemplate};

/// A made-up VIN.
const VIN: &str = "5YJ3E1EA1JF000001";
/// Room for exactly two billed requests a day.
const LIMIT: Microdollars = Microdollars::new(4_000);
/// What the mock's region endpoint answers: a host that is not on the allow-list, so the client
/// stays on the mock.
const UNKNOWN_REGION: &str = "https://fleet-api.example.invalid";

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    match run() {
        Ok(0) => ExitCode::SUCCESS,
        Ok(failed) => {
            eprintln!("{failed} claim(s) did not hold");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Res<u32> {
    let mut report = Report::default();
    let stage = Stage::start()?;
    let paid = GetVehicleData::new(VIN, vec![DataEndpoint::ChargeState])?;
    let free = GetVehicle::new(VIN)?;
    let today = DayKey::new(20_000);

    println!("A mock Fleet API on a loopback port; the real client sends to it through a guard.");
    println!("Daily limit {LIMIT}; one billed request is tagged $0.002.");

    // --- 1. Up to the limit ---------------------------------------------------------------
    report.scene("Two billed calls fit within the limit");
    let mut guard = DailyLimitGuard::new(LIMIT);
    let first = guard.send(today, &paid, |r| stage.client.send(r));
    let second = guard.send(today, &paid, |r| stage.client.send(r));
    report.seen(&stage)?;
    report.claim("both calls succeed", first.is_ok() && second.is_ok());
    report.claim(
        "billed requests the server received: 2",
        stage.billed_requests()? == 2,
    );
    report.claim(
        "spent today: $0.004000, exactly the limit (a total at the limit is allowed)",
        guard.spent(today) == LIMIT,
    );

    // --- 2. At the limit ------------------------------------------------------------------
    report.scene("At the limit: the next billed call is refused before it is sent");
    let before = stage.all_requests()?;
    let mut called = false;
    let third = guard.send(today, &paid, |r| {
        called = true;
        stage.client.send(r)
    });
    report.seen(&stage)?;
    if let Err(e) = &third {
        report.note(&format!("refused with: {}", chain(e)));
    }
    report.claim(
        "the call is refused because the limit would be exceeded",
        matches!(
            &third,
            Err(GuardError::Refused(LimitError::Exceeded { .. }))
        ),
    );
    report.claim("the send function was not called", !called);
    report.claim(
        "billed requests the server received: still 2",
        stage.billed_requests()? == 2,
    );
    report.claim(
        "requests of any kind the server received since: 0",
        stage.all_requests()? == before,
    );
    report.claim(
        "spent today: unchanged at $0.004000",
        guard.spent(today) == LIMIT,
    );

    // --- 3. A free call ---------------------------------------------------------------------
    report.scene("At the limit: a free call still goes out and costs nothing");
    let state = guard.send(today, &free, |r| stage.client.send(r));
    report.seen(&stage)?;
    report.claim("the free call succeeds", state.is_ok());
    report.claim(
        "free requests the server received: 1",
        stage.requests_to(&stage.vehicle_path())? == 1,
    );
    report.claim("spent today: still $0.004000", guard.spent(today) == LIMIT);

    // --- 4. The next run ----------------------------------------------------------------------
    report.scene("The next run reads the total from a ledger file and refuses too");
    let ledger = stage.dir.0.join("ledger.txt");
    let entry = guard.entry().ok_or("the guard counted no day")?;
    save_ledger(&ledger, entry)?;
    let loaded = load_ledger(&ledger)?.ok_or("the ledger file was not written")?;
    report.note(&format!(
        "ledger file holds day {} and {} spent",
        loaded.day.get(),
        loaded.spent
    ));
    let mut resumed = DailyLimitGuard::resume(LIMIT, loaded);
    let before = stage.all_requests()?;
    // A program that keeps a ledger admits the call, saves, and only then sends it once. The
    // send is written out here so that a guard which admitted the call would show on the server.
    let admitted = resumed.admit(today, &paid);
    if admitted.is_ok() {
        save_ledger(&ledger, resumed.entry().ok_or("the guard counted no day")?)?;
        let _ = stage.client.send(&paid);
    }
    report.seen(&stage)?;
    report.claim(
        "the resumed guard refuses the billed call",
        matches!(admitted, Err(LimitError::Exceeded { .. })),
    );
    report.claim(
        "requests of any kind the server received since: 0",
        stage.all_requests()? == before,
    );
    report.claim(
        "billed requests the server received: still 2",
        stage.billed_requests()? == 2,
    );

    // --- 5. The next day ----------------------------------------------------------------------
    report.scene("The next day starts a new total");
    let tomorrow = DayKey::new(today.get() + 1);
    resumed.admit(tomorrow, &paid)?;
    save_ledger(&ledger, resumed.entry().ok_or("the guard counted no day")?)?;
    let sent = stage.client.send(&paid);
    report.seen(&stage)?;
    report.claim("the billed call is admitted and succeeds", sent.is_ok());
    report.claim(
        "billed requests the server received: 3",
        stage.billed_requests()? == 3,
    );
    report.claim(
        "the ledger file holds $0.002000 for the new day",
        load_ledger(&ledger)?.map(|e| (e.day, e.spent))
            == Some((tomorrow, Microdollars::new(2_000))),
    );

    report.claim(
        "token refreshes: 0",
        stage.refreshes.load(Ordering::SeqCst) == 0,
    );
    let expected = format!("Bearer {}", stage.token);
    let received = stage.received()?;
    report.claim(
        &format!(
            "all {} requests the server received carried the seeded token",
            received.len()
        ),
        !received.is_empty()
            && received
                .iter()
                .all(|r| r.header("authorization") == Some(expected.as_str())),
    );

    println!(
        "\n{} of {} claims held",
        report.held,
        report.held + report.failed
    );
    Ok(report.failed)
}

/// An error and its sources on one line.
fn chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut next = e.source();
    while let Some(cause) = next {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        next = cause.source();
    }
    text
}

// --- The stage: one mock server, one token directory, one client ------------------------------

struct Stage {
    server: MockServer,
    client: Client,
    dir: TokenDir,
    refreshes: Arc<AtomicUsize>,
    /// The access token seeded in the token file.
    token: String,
}

impl Stage {
    fn start() -> Res<Self> {
        let server = MockServer::start();
        let region = serde_json::json!({
            "response": { "region": "na", "fleet_api_base_url": UNKNOWN_REGION }
        });
        mount(&server, "/api/1/users/region", 200, &region.to_string());
        let vehicle = format!(r#"{{"response":{{"id":1,"vin":"{VIN}","state":"online"}}}}"#);
        mount(&server, &format!("/api/1/vehicles/{VIN}"), 200, &vehicle);
        let data =
            format!(r#"{{"response":{{"vin":"{VIN}","charge_state":{{"battery_level":71}}}}}}"#);
        mount(
            &server,
            &format!("/api/1/vehicles/{VIN}/vehicle_data"),
            200,
            &data,
        );

        let dir = TokenDir::create()?;
        let token = fake_jwt();
        dir.seed(&token)?;
        let refreshes = Arc::new(AtomicUsize::new(0));
        let refresher = CountingRefresher(Arc::clone(&refreshes));
        let tokens = TokenManager::new(dir.0.clone(), Arc::new(refresher));
        let client = Client::builder(tokens)
            .bootstrap_region(fleetwire::Url::parse(&server.uri())?)
            .build()?;
        Ok(Self {
            server,
            client,
            dir,
            refreshes,
            token,
        })
    }

    fn vehicle_path(&self) -> String {
        format!("/api/1/vehicles/{VIN}")
    }

    fn billed_path(&self) -> String {
        format!("/api/1/vehicles/{VIN}/vehicle_data")
    }

    /// The mock server's journal. A server that kept none is an error, never "nothing received":
    /// every claim in this example is only as good as this record.
    fn received(&self) -> Res<Vec<Request>> {
        self.server
            .received_requests()
            .ok_or_else(|| "the mock server kept no request journal".into())
    }

    fn requests_to(&self, at: &str) -> Res<usize> {
        Ok(self
            .received()?
            .iter()
            .filter(|r| r.url.path() == at)
            .count())
    }

    fn billed_requests(&self) -> Res<usize> {
        self.requests_to(&self.billed_path())
    }

    fn all_requests(&self) -> Res<usize> {
        Ok(self.received()?.len())
    }

    /// Everything the server received so far, in order of first arrival, with the VIN masked.
    fn seen(&self) -> Res<String> {
        let mut seen: Vec<(String, usize)> = Vec::new();
        for r in self.received()? {
            let label = format!("{} {}", r.method, r.url.path().replace(VIN, "{vin}"));
            match seen.iter_mut().find(|(l, _)| *l == label) {
                Some((_, n)) => *n += 1,
                None => seen.push((label, 1)),
            }
        }
        if seen.is_empty() {
            return Ok("nothing".to_owned());
        }
        let parts: Vec<String> = seen
            .iter()
            .map(|(label, n)| match n {
                1 => label.clone(),
                _ => format!("{label} (x{n})"),
            })
            .collect();
        Ok(parts.join(", "))
    }
}

fn mount(server: &MockServer, at: &str, status: u16, body: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_raw(body.as_bytes().to_vec(), "application/json"),
        )
        .mount(server);
}

/// Stands in for the token endpoint and counts its calls. The seeded token stays valid for the
/// whole run, so the last claim checks that this was never called.
struct CountingRefresher(Arc<AtomicUsize>);

impl TokenRefresher for CountingRefresher {
    fn refresh(&self, _refresh_token: &str) -> Result<Refreshed, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Refreshed::new(
            fake_jwt(),
            "demo-refresh-1".to_owned(),
            28_800,
        ))
    }
}

/// An unsigned JWT with read-only scopes. The client reads the claim without verifying the
/// signature; the server stays the authority.
fn fake_jwt() -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let payload = serde_json::json!({
        "scp": ["openid", "offline_access", "vehicle_device_data"],
        "exp": 9_999_999_999u64,
    });
    format!(
        "{}.{}.unsigned",
        b64.encode(br#"{"alg":"none","typ":"JWT"}"#),
        b64.encode(payload.to_string()),
    )
}

/// An owner-only directory under the system temp directory for the token file and the ledger,
/// removed on drop.
///
/// The client refuses a token directory or file that anyone else can read, so the modes are set
/// explicitly here rather than left to the process umask.
struct TokenDir(PathBuf);

impl TokenDir {
    fn create() -> std::io::Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("fleetwire-daily-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        set_mode(&dir, 0o700)?;
        Ok(Self(dir))
    }

    /// Writes a token file that is valid for a long time, so the run never needs a refresh.
    fn seed(&self, access_token: &str) -> std::io::Result<()> {
        use std::io::Write as _;
        let file = self.0.join("tokens.json");
        let body = serde_json::json!({
            "access_token": access_token,
            "refresh_token": "demo-refresh-0",
            "expires_at": 4_000_000_000u64,
        });
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?;
        f.write_all(body.to_string().as_bytes())?;
        set_mode(&file, 0o600)
    }
}

impl Drop for TokenDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn set_mode(at: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(mode))
}

// --- Output ----------------------------------------------------------------------------------

#[derive(Default)]
struct Report {
    scenes: u32,
    held: u32,
    failed: u32,
}

impl Report {
    fn scene(&mut self, title: &str) {
        self.scenes += 1;
        println!("\n{}. {title}", self.scenes);
    }

    /// Prints what the mock server has received so far: the evidence the claims below are
    /// checked against.
    fn seen(&self, stage: &Stage) -> Res<()> {
        println!("   server saw: {}", stage.seen()?);
        Ok(())
    }

    fn note(&self, text: &str) {
        println!("   .. {text}");
    }

    fn claim(&mut self, what: &str, holds: bool) {
        if holds {
            self.held += 1;
            println!("   ok {what}");
        } else {
            self.failed += 1;
            println!("   FAILED {what}");
        }
    }
}
