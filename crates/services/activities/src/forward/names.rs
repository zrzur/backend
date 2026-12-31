//! Where developers' servers are. Names are looked up here, once for everybody
//! who waits for the same one, and kept for a moment, good or bad. Only public
//! addresses come out, also of what was kept; the connection is made to
//! exactly these.
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures::{
    future::{BoxFuture, Shared},
    FutureExt as _,
};
use tokio::sync::Semaphore;

use super::rules;

/// How long an answer is good, also a bad one
const KEEP: Duration = Duration::from_secs(30);
/// Longest a request waits for one
const WAIT: Duration = Duration::from_secs(3);
/// Lookups of one activity at once. A place is free again when the system is
/// done with it, not when nobody waits any more
const AT_ONCE: usize = 4;

type Found = Shared<BoxFuture<'static, Arc<[IpAddr]>>>;
type Ask = Arc<dyn Fn(String) -> BoxFuture<'static, Vec<IpAddr>> + Send + Sync>;

pub struct Names {
    /// `localhost` as a name; never on a host others can reach
    local: bool,
    ask: Ask,
    known: Mutex<HashMap<String, (Instant, Found)>>,
    /// by activity
    places: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl Names {
    pub fn new(local: bool) -> Self {
        Self::asking(
            local,
            Arc::new(|name| {
                async move { tokio::net::lookup_host((name.as_str(), 0)).await.map(|found| found.map(|at| at.ip()).collect()).unwrap_or_default() }.boxed()
            }),
        )
    }

    pub fn asking(local: bool, ask: Ask) -> Self {
        Self { local, ask, known: Mutex::default(), places: Mutex::default() }
    }

    /// Looks a name up for an activity, before a request goes there. Whether
    /// there is an address to connect to
    pub async fn find(&self, app: &str, name: &str) -> bool {
        if self.local && matches!(name, "localhost" | "127.0.0.1" | "[::1]") {
            return true;
        }
        let Some(found) = self.lookup(app, name) else { return false };
        match tokio::time::timeout(WAIT, found).await {
            Ok(found) => found.iter().any(rules::is_public_ip),
            Err(_) => false,
        }
    }

    fn lookup(&self, app: &str, name: &str) -> Option<Found> {
        let mut known = self.known.lock().unwrap();
        if let Some((at, found)) = known.get(name)
            && at.elapsed() < KEEP
        {
            return Some(found.clone());
        }
        let place = {
            let mut places = self.places.lock().unwrap();
            places.retain(|_, place| Arc::strong_count(place) > 1 || place.available_permits() < AT_ONCE);
            places.entry(app.to_owned()).or_insert_with(|| Arc::new(Semaphore::new(AT_ONCE))).clone()
        };
        let place = place.try_acquire_owned().ok()?;
        let looking = (self.ask)(name.to_owned());
        // on its own: it goes on when the first who asked goes away
        let looking = tokio::spawn(async move {
            let found: Arc<[IpAddr]> = looking.await.into();
            drop(place);
            found
        });
        let found = async move {
            match tokio::time::timeout(WAIT, looking).await {
                Ok(Ok(found)) => found,
                _ => Arc::from([]),
            }
        };
        let found = found.boxed().shared();
        // a little longer than it is good, for connections that are being made
        known.retain(|_, (at, _)| at.elapsed() < 2 * KEEP);
        known.insert(name.to_owned(), (Instant::now(), found.clone()));
        Some(found)
    }

    fn kept(&self, name: &str) -> Option<Found> {
        self.known.lock().unwrap().get(name).filter(|(at, _)| at.elapsed() < 2 * KEEP).map(|(_, found)| found.clone())
    }
}

/// The client's side: only what [`Names::find`] looked up
impl reqwest::dns::Resolve for Names {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let local = self.local && name.as_str() == "localhost";
        let kept = self.kept(name.as_str());
        Box::pin(async move {
            let found: Vec<SocketAddr> = if local {
                vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 0))]
            } else {
                let kept = kept.ok_or("nobody looked it up")?.await;
                kept.iter().filter(|ip| rules::is_public_ip(ip)).map(|ip| SocketAddr::new(*ip, 0)).collect()
            };
            if found.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(found.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use reqwest::dns::Resolve as _;

    use super::*;

    /// A system whose answers are set, and how often it was asked
    fn system(answer: impl Fn(&str) -> (u64, Vec<IpAddr>) + Send + Sync + 'static) -> (Names, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let ask = move |name: String| {
            count.fetch_add(1, Relaxed);
            let (millis, found) = answer(&name);
            async move {
                tokio::time::sleep(Duration::from_millis(millis)).await;
                found
            }
            .boxed()
        };
        (Names::asking(false, Arc::new(ask)), asked)
    }
    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }
    async fn addresses(names: &Names, name: &str) -> Vec<IpAddr> {
        names.resolve(name.parse().unwrap()).await.map(|found| found.map(|at| at.ip()).collect()).unwrap_or_default()
    }

    #[tokio::test]
    async fn asked_once_and_kept_good_or_bad() {
        let (names, asked) = system(|name| (30, if name == "good.org" { vec![ip("1.1.1.1")] } else { vec![] }));
        let all = futures::future::join_all((0..50).map(|_| names.find("a", "good.org"))).await;
        assert!(all.into_iter().all(|good| good));
        assert_eq!(asked.load(Relaxed), 1, "one lookup for everybody who waits");
        assert!(names.find("b", "good.org").await && asked.load(Relaxed) == 1, "also of another activity");
        for _ in 0..20 {
            assert!(!names.find("a", "bad.org").await);
        }
        assert_eq!(asked.load(Relaxed), 2, "a bad answer is kept too");
        assert_eq!(addresses(&names, "good.org").await, [ip("1.1.1.1")]);
        assert!(addresses(&names, "never-asked.org").await.is_empty(), "the client itself looks nothing up");
        assert_eq!(asked.load(Relaxed), 2);
        // too old: asked again
        names.known.lock().unwrap().get_mut("good.org").unwrap().0 -= KEEP;
        assert!(names.find("a", "good.org").await && asked.load(Relaxed) == 3);
    }

    #[tokio::test]
    async fn one_activity_cannot_use_up_the_lookups() {
        let (names, asked) = system(|name| (if name.starts_with("slow") { 60_000 } else { 0 }, vec![ip("1.1.1.1")]));
        let names = Arc::new(names);
        for i in 0..30 {
            let names = names.clone();
            tokio::spawn(async move { names.find("bad", &format!("slow{i}.org")).await });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(asked.load(Relaxed), AT_ONCE);
        let started = Instant::now();
        assert!(names.find("good", "fast.org").await && started.elapsed() < Duration::from_secs(1));
        // cut after its own time; the place stays taken while the system looks
        assert!(!names.find("good", "slow.org").await);
        assert!(started.elapsed() < WAIT + Duration::from_secs(1));
        assert!(!names.find("bad", "other.org").await);
    }

    #[tokio::test]
    async fn what_was_kept_is_looked_at_again() {
        let (names, _) = system(|_| (0, vec![ip("10.0.0.1"), ip("1.1.1.1"), ip("169.254.169.254")]));
        assert!(names.find("a", "mixed.org").await);
        for _ in 0..3 {
            assert_eq!(addresses(&names, "mixed.org").await, [ip("1.1.1.1")]);
        }
        let (names, _) = system(|_| (0, vec![ip("127.0.0.1")]));
        for _ in 0..3 {
            assert!(!names.find("a", "inside.org").await && addresses(&names, "inside.org").await.is_empty());
        }
    }
}
