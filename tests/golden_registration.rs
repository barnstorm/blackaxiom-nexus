//! FROZEN (SCALE-1). Do not edit. A seeded sequence of authority registrations on one composition; every answer is
//! logged, and the log's hash is printed with the checkpoint's. The same lines must come out before and after the change.
//!
//! NEXUS_GOLDEN_SEEDS="1;2;3" picks the sequences. NEXUS_GOLDEN_EXPECT=<file> compares the printed lines with a file.
//! NEXUS_GOLDEN_TRACE=1 prints every step, to find the first one that differs.
use nexus::{Composition, Slots};

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

fn fresh() -> Composition {
    let slots = Slots { world: None, agency: None, narrative: None, host: None, physical: None, clock: "golden:clock".into(), coordinator: None };
    Composition::new("golden", &slots, &[]).unwrap()
}

fn run(seed: u64, steps: usize, trace: bool) -> String {
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut comp = fresh();
    // Few names, and the same names serve as agent ids and as world entities, so that the two-names refusals happen.
    let names = 5 + rng.next(8);
    let name = |i: u64| format!("n{i}");
    let mut log = String::new();
    let (mut ok, mut refused) = (0u32, 0u32);
    for step in 0..steps {
        let a = name(rng.next(names));
        let b = name(rng.next(names));
        let who = format!("holder:{}", rng.next(3));
        let op = format!("op:{}", rng.next(2));
        let (what, r) = match rng.next(10) {
            0..=3 => (format!("controller {a} {who}"), comp.register_decision_controller(&a, &who)),
            4..=6 => (format!("identity {a} {b}"), comp.register_identity(&a, &b)),
            7..=8 => (format!("assign {op} {a} {who}"), comp.assign_execution_authority(&op, Some(&a), &who)),
            _ => (format!("assign {op} any {who}"), comp.assign_execution_authority(&op, None, &who)),
        };
        let line = match &r {
            Ok(()) => {
                ok += 1;
                format!("{step} {what} -> ok")
            }
            Err(e) => {
                refused += 1;
                format!("{step} {what} -> {:?} {}", e.code, e.message)
            }
        };
        if trace {
            println!("TRACE seed={seed} {line}");
        }
        log.push_str(&line);
        log.push('\n');
    }
    format!("GOLDEN seed={seed} steps={steps} ok={ok} refused={refused} log={} checkpoint={}", nexus::json::sha256_hex(log.as_bytes()), nexus::json::hash(&comp.checkpoint()))
}

#[test]
fn golden_registration_results() {
    let seeds = std::env::var("NEXUS_GOLDEN_SEEDS").unwrap_or_else(|_| "1;2;3;4;5;6".into());
    let trace = std::env::var("NEXUS_GOLDEN_TRACE").is_ok();
    let mut out = String::new();
    for s in seeds.split(';').filter(|s| !s.is_empty()) {
        let line = run(s.trim().parse().unwrap(), 600, trace);
        println!("{line}");
        out.push_str(&line);
        out.push('\n');
    }
    if let Ok(path) = std::env::var("NEXUS_GOLDEN_EXPECT") {
        let want = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert_eq!(out, want, "the results differ from the golden file {path}");
    }
}

/// Registers a controller and an identity for each of n actors and prints the time. Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn registration_time() {
    for n in [2_000usize, 20_000] {
        let mut comp = fresh();
        let t = std::time::Instant::now();
        for i in 0..n {
            comp.register_decision_controller(&format!("actor:{i:06}"), "agency:1").unwrap();
            comp.register_identity(&format!("actor:{i:06}"), &format!("individual:{i:06}")).unwrap();
        }
        println!("REGTIME n={n} us={}", t.elapsed().as_micros());
        assert_eq!(comp.register_decision_controller("actor:000001", "host:1").unwrap_err().code, nexus::ErrorCode::DuplicateConflict);
        assert_eq!(comp.register_decision_controller("individual:000001", "host:1").unwrap_err().code, nexus::ErrorCode::DuplicateConflict);
        assert_eq!(comp.register_identity("actor:000001", "individual:000002").unwrap_err().code, nexus::ErrorCode::DuplicateConflict);
        assert_eq!(comp.register_identity("actor:000003", "individual:000003").map_err(|e| e.message), Ok(()));
    }
}
