//! Native C ABI conformance tests for `include/nexus.h` and `nexus::abi` (NEXUS §16, I-03;
//! BA-CAR-002 SYS-R01 Compatibility Lanes 1 & 12, SYS-R04.T6, tw 266, tw 267).

use nexus::abi::*;
use nexus::{cap, json, Envelope, ErrorCode, ServiceDescriptor, Value, PROTOCOL};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

fn view_of(s: &str) -> SimView {
    SimView {
        data: s.as_ptr(),
        len: s.len(),
    }
}

/// tw 266: `SimSession::from_value` must serialize and restore registered service descriptors and authority
/// owners instead of creating an empty `Registry::new()`.
#[test]
fn tw_266_sim_session_checkpoint_restore_preserves_registered_owners() {
    unsafe {
        let cfg = r#"{"session_id":"session:tw266"}"#;
        let mut sess: *mut SimSession = std::ptr::null_mut();
        assert_eq!(sim_create(view_of(cfg), &mut sess), NX_OK);
        assert!(!sess.is_null());

        let mut edict = ServiceDescriptor::new("edict:1", "edict", "0.1.0");
        edict.authority_scopes = vec!["world.entities".into(), "world.facts".into()];
        edict.capabilities.insert(cap::STATE_QUERY.into());
        let edict_json = json::encode(&edict.to_value());
        assert_eq!(sim_register(sess, view_of(&edict_json)), NX_OK);

        let mut animus = ServiceDescriptor::new("animus:1", "animus", "0.1.0");
        animus.authority_scopes = vec!["agent.plans".into()];
        animus.capabilities.insert(cap::DECISION_COLLECT.into());
        let animus_json = json::encode(&animus.to_value());
        assert_eq!(sim_register(sess, view_of(&animus_json)), NX_OK);

        assert_eq!(sim_start(sess), NX_OK);
        assert_eq!(sim_advance(sess, 5, 0), NX_OK);

        let mut cp = SimBuffer {
            data: std::ptr::null_mut(),
            len: 0,
        };
        assert_eq!(sim_checkpoint(sess, &mut cp), NX_OK);
        assert!(!cp.data.is_null() && cp.len > 0);

        let mut restored: *mut SimSession = std::ptr::null_mut();
        assert_eq!(
            sim_restore(
                SimView {
                    data: cp.data,
                    len: cp.len,
                },
                &mut restored,
            ),
            NX_OK
        );
        assert!(!restored.is_null());

        // Registered services and authority owners must survive restore.
        assert_eq!((*restored).registry.get("edict:1"), Some(&edict));
        assert_eq!((*restored).registry.get("animus:1"), Some(&animus));
        assert_eq!((*restored).registry.owner_of("world.entities"), Some("edict:1"));
        assert_eq!((*restored).registry.owner_of("world.facts"), Some("edict:1"));
        assert_eq!((*restored).registry.owner_of("agent.plans"), Some("animus:1"));

        // Registering a conflicting owner on the restored session must fail with DuplicateConflict.
        let mut rival = ServiceDescriptor::new("rival:1", "world", "0.1.0");
        rival.authority_scopes = vec!["world.entities".into()];
        let rival_json = json::encode(&rival.to_value());
        assert_eq!(
            sim_register(restored, view_of(&rival_json)),
            ErrorCode::DuplicateConflict.abi_status(),
            "restored registry must reject conflicting authority owner"
        );

        // Unsupported checkpoint schema version must fail with IncompatibleVersion without allocating.
        let mut bad_cp_val =
            json::parse_bytes(std::slice::from_raw_parts(cp.data, cp.len)).unwrap();
        if let Value::Map(m) = &mut bad_cp_val {
            m.insert("version".into(), 99.into());
        }
        let bad_cp_str = json::encode(&bad_cp_val);
        let mut bad_out: *mut SimSession = std::ptr::null_mut();
        assert_eq!(
            sim_restore(view_of(&bad_cp_str), &mut bad_out),
            ErrorCode::IncompatibleVersion.abi_status()
        );
        assert!(bad_out.is_null());

        sim_buffer_free(cp);
        sim_destroy(restored);
        sim_destroy(sess);
    }
}

/// tw 267: `SimSession` must route and dispatch buffered `Envelope`s to registered services through the C ABI,
/// returning delivery confirmations via `sim_poll`, handling unregistered destinations and missing/failing
/// handlers without silent loss, and surviving checkpoint/restore.
#[test]
fn tw_267_sim_session_routes_and_dispatches_envelopes_to_registered_services() {
    struct HandlerState {
        delivered: Mutex<Vec<Envelope>>,
        fail_next: Mutex<Option<i32>>,
    }

    unsafe extern "C" fn rust_handler(user_data: *mut c_void, view: SimView) -> i32 {
        let st = &*(user_data as *const HandlerState);
        if let Some(code) = st.fail_next.lock().unwrap().take() {
            return code;
        }
        let bytes = std::slice::from_raw_parts(view.data, view.len);
        let Ok(text) = std::str::from_utf8(bytes) else {
            return ErrorCode::InvalidSchema.abi_status();
        };
        let Ok(env) = Envelope::decode(text) else {
            return ErrorCode::InvalidSchema.abi_status();
        };
        st.delivered.lock().unwrap().push(env);
        NX_OK
    }

    let make_env = |msg_id: &str, dest: &str, corr: &str, qty: i64| {
        Envelope {
            protocol: PROTOCOL,
            schema_id: "sim:action.submit".into(),
            schema_version: 1,
            message_id: msg_id.into(),
            session_id: "session:tw267".into(),
            source: "host:1".into(),
            destination: dest.into(),
            sequence: 1,
            logical_tick: 1,
            correlation_id: corr.into(),
            causation_refs: vec!["ev:root".into()],
            payload: Value::map([("quantity", qty.into())]),
        }
        .encode()
    };

    unsafe {
        let mut sess: *mut SimSession = std::ptr::null_mut();
        assert_eq!(sim_create(view_of(r#"{"session_id":"session:tw267"}"#), &mut sess), NX_OK);

        let mut d = ServiceDescriptor::new("edict:1", "edict", "0.1.0");
        d.authority_scopes = vec!["world.entities".into()];
        let d_json = json::encode(&d.to_value());
        assert_eq!(sim_register(sess, view_of(&d_json)), NX_OK);

        let state = Box::new(HandlerState {
            delivered: Mutex::new(Vec::new()),
            fail_next: Mutex::new(None),
        });
        let ud = &*state as *const HandlerState as *mut c_void;

        // Registering a handler for an unregistered service fails with UnknownReference.
        assert_eq!(
            sim_register_handler(sess, view_of("ghost:1"), Some(rust_handler), ud),
            ErrorCode::UnknownReference.abi_status()
        );

        // Dispatch before start fails with InvalidTransition and initializes out_dispatched to 0.
        let mut count: u32 = 99;
        assert_eq!(
            sim_dispatch(sess, 0, &mut count),
            ErrorCode::InvalidTransition.abi_status()
        );
        assert_eq!(count, 0);

        assert_eq!(sim_start(sess), NX_OK);

        // Receive two envelopes for edict:1 before attaching a handler: dispatch fails ProviderUnavailable
        // without losing either envelope.
        let e1 = make_env("m:1", "edict:1", "corr:1", 5);
        let e2 = make_env("m:2", "edict:1", "corr:2", 9);
        assert_eq!(sim_receive(sess, view_of(&e1)), NX_OK);
        assert_eq!(sim_receive(sess, view_of(&e2)), NX_OK);
        // Drain the two receive acks.
        for _ in 0..2 {
            let mut b = SimBuffer { data: std::ptr::null_mut(), len: 0 };
            assert_eq!(sim_poll(sess, &mut b), NX_OK);
            assert!(!b.data.is_null());
            sim_buffer_free(b);
        }
        assert_eq!(
            sim_dispatch(sess, 0, &mut count),
            ErrorCode::ProviderUnavailable.abi_status()
        );
        assert_eq!(count, 0);

        // Attach handler and dispatch bounded by max_messages = 1: only m:1 is delivered.
        assert_eq!(
            sim_register_handler(sess, view_of("edict:1"), Some(rust_handler), ud),
            NX_OK
        );
        assert_eq!(sim_dispatch(sess, 1, &mut count), NX_OK);
        assert_eq!(count, 1);
        assert_eq!(state.delivered.lock().unwrap().len(), 1);
        assert_eq!(state.delivered.lock().unwrap()[0].message_id, "m:1");
        assert_eq!(
            state.delivered.lock().unwrap()[0].payload.get("quantity"),
            Some(&Value::Int(5))
        );

        // Delivery confirmation envelope is pollable via sim_poll.
        let mut deliv_buf = SimBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(sim_poll(sess, &mut deliv_buf), NX_OK);
        assert!(!deliv_buf.data.is_null());
        let deliv_str = std::str::from_utf8(std::slice::from_raw_parts(deliv_buf.data, deliv_buf.len)).unwrap();
        let deliv_env = Envelope::decode(deliv_str).unwrap();
        assert_eq!(deliv_env.schema_id, "sim:message.delivered");
        assert_eq!(deliv_env.source, "edict:1");
        assert_eq!(deliv_env.correlation_id, "corr:1");
        assert_eq!(deliv_env.payload.get("message_id"), Some(&Value::from("m:1")));
        sim_buffer_free(deliv_buf);

        // Handler error leaves m:2 queued (no silent drop).
        *state.fail_next.lock().unwrap() = Some(ErrorCode::ProviderUnavailable.abi_status());
        assert_eq!(
            sim_dispatch(sess, 0, &mut count),
            ErrorCode::ProviderUnavailable.abi_status()
        );
        assert_eq!(count, 0);

        // Checkpoint while m:2 is still pending dispatch, restore into a fresh session, attach handler, and dispatch!
        let mut cp = SimBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(sim_checkpoint(sess, &mut cp), NX_OK);
        let mut restored: *mut SimSession = std::ptr::null_mut();
        assert_eq!(
            sim_restore(SimView { data: cp.data, len: cp.len }, &mut restored),
            NX_OK
        );
        sim_buffer_free(cp);

        let state_r = Box::new(HandlerState {
            delivered: Mutex::new(Vec::new()),
            fail_next: Mutex::new(None),
        });
        let ud_r = &*state_r as *const HandlerState as *mut c_void;
        assert_eq!(
            sim_register_handler(restored, view_of("edict:1"), Some(rust_handler), ud_r),
            NX_OK
        );
        assert_eq!(sim_dispatch(restored, 0, &mut count), NX_OK);
        assert_eq!(count, 1);
        assert_eq!(state_r.delivered.lock().unwrap().len(), 1);
        assert_eq!(state_r.delivered.lock().unwrap()[0].message_id, "m:2");

        // Unregistered destination envelope fails dispatch with UnknownReference.
        let e_unknown = make_env("m:unknown", "missing:9", "corr:u", 1);
        assert_eq!(sim_receive(restored, view_of(&e_unknown)), NX_OK);
        assert_eq!(
            sim_dispatch(restored, 0, &mut count),
            ErrorCode::UnknownReference.abi_status()
        );
        assert_eq!(count, 0);

        sim_destroy(restored);
        sim_destroy(sess);
    }
}

/// SYS-R01 / SYS-R04.T6: every `#define` constant in `include/nexus.h` matches the Rust ABI constants and
/// `ErrorCode::abi_status()`.
#[test]
fn sys_r01_header_constants_match_rust_abi() {
    let header = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("include/nexus.h"),
    )
    .expect("read include/nexus.h");
    let define = |name: &str| -> i64 {
        let line = header
            .lines()
            .find(|l| l.split_whitespace().nth(1) == Some(name))
            .unwrap_or_else(|| panic!("{name} is not defined in include/nexus.h"));
        line.split_whitespace()
            .nth(2)
            .unwrap()
            .trim_end_matches('u')
            .parse()
            .unwrap()
    };
    assert_eq!(define("NX_ABI_VERSION"), NX_ABI_VERSION as i64);
    assert_eq!(define("NX_OK"), NX_OK as i64);
    assert_eq!(define("NX_PANIC"), NX_PANIC as i64);
    assert_eq!(define("NX_NULL_ARGUMENT"), NX_NULL_ARGUMENT as i64);
    for code in [
        ErrorCode::InvalidSchema,
        ErrorCode::UnknownReference,
        ErrorCode::NotAuthorised,
        ErrorCode::PreconditionFailed,
        ErrorCode::InsufficientResource,
        ErrorCode::RevisionConflict,
        ErrorCode::DuplicateConflict,
        ErrorCode::InvalidTransition,
        ErrorCode::IncompatibleVersion,
        ErrorCode::WorkLimitReached,
        ErrorCode::StaleCursor,
        ErrorCode::HistoryGap,
        ErrorCode::ProviderUnavailable,
        ErrorCode::MissingCapability,
        ErrorCode::Unsupported,
    ] {
        assert_eq!(
            define(&format!("NX_{}", code.as_str())),
            code.abi_status() as i64,
            "header constant NX_{} mismatch",
            code.as_str()
        );
    }
    assert_eq!(
        define("NX_INTERNAL_ERROR"),
        ErrorCode::Internal.abi_status() as i64
    );
}

/// The directory that holds the library this test was built with.
///
/// `cargo test` builds the cdylib with the test but does not copy it up to `target/<profile>`; only `cargo build` does.
/// So it is looked for where the build leaves it, under the nearest ancestor of this test's executable that holds one:
/// the directory itself, `deps/` (the classic layout) and `build/<package>/<unit>/out/` (the build-directory layout, where
/// the library's unit is a sibling of the test's). Of those the most recently built is the one this run built, so an
/// older copy a past `cargo build` left in the profile directory is not preferred over it.
fn library_dir(lib_name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    for dir in exe.ancestors().skip(1) {
        let mut found: Vec<PathBuf> = [dir.to_path_buf(), dir.join("deps")]
            .into_iter()
            .map(|d| d.join(lib_name))
            .filter(|p| p.is_file())
            .collect();
        if let Ok(units) = std::fs::read_dir(dir.join("build").join(env!("CARGO_PKG_NAME"))) {
            found.extend(
                units
                    .flatten()
                    .map(|u| u.path().join("out").join(lib_name))
                    .filter(|p| p.is_file()),
            );
        }
        let built = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Some(newest) = found.into_iter().max_by_key(built) {
            return newest.parent().expect("a file has a directory").to_path_buf();
        }
    }
    panic!("no {lib_name} built under any ancestor of {}", exe.display())
}

/// SYS-R01 (Lanes 1 & 12) / SYS-R04.T6 / NEXUS §16 / I-03: compile and run a real C11 consumer program
/// (`tests/c_smoke.c`) against `include/nexus.h` and the built `nexus` cdylib, exercising resource ownership,
/// buffer release, error handling, lifecycle, registered-owner restore (`tw 266`), and service routing/dispatch
/// (`tw 267`).
#[test]
fn sys_r01_compiled_c11_consumer_smoke_test() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let include_dir = manifest_dir.join("include");
    let c_src = manifest_dir.join("tests").join("c_smoke.c");
    assert!(include_dir.join("nexus.h").exists(), "include/nexus.h must exist");
    assert!(c_src.exists(), "tests/c_smoke.c must exist");

    #[cfg(target_os = "windows")]
    let lib_name = "nexus.dll";
    #[cfg(target_os = "macos")]
    let lib_name = "libnexus.dylib";
    #[cfg(all(unix, not(target_os = "macos")))]
    let lib_name = "libnexus.so";

    let target_profile_dir = library_dir(lib_name);

    let compiler = std::env::var("NEXUS_CC")
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(|| {
            ["gcc", "clang", "cc"]
                .into_iter()
                .find(|cc| {
                    Command::new(cc)
                        .arg("--version")
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(false)
                })
                .map(str::to_string)
        })
        .expect("a C compiler (NEXUS_CC, gcc, clang, or cc) must be available to run the C11 ABI smoke test");

    #[cfg(target_os = "windows")]
    let link_file = if compiler.to_ascii_lowercase().contains("clang")
        && target_profile_dir.join("nexus.dll.lib").exists()
    {
        target_profile_dir.join("nexus.dll.lib")
    } else {
        target_profile_dir.join(lib_name)
    };
    #[cfg(not(target_os = "windows"))]
    let link_file = target_profile_dir.join(lib_name);

    let unique = format!("nexus_c_smoke_{}", std::process::id());
    #[cfg(target_os = "windows")]
    let out_bin = std::env::temp_dir().join(format!("{unique}.exe"));
    #[cfg(not(target_os = "windows"))]
    let out_bin = std::env::temp_dir().join(&unique);

    let mut compile_cmd = Command::new(&compiler);
    compile_cmd
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-I")
        .arg(&include_dir)
        .arg(&c_src)
        .arg(&link_file)
        .arg("-o")
        .arg(&out_bin);
    #[cfg(any(unix, target_os = "macos"))]
    compile_cmd.arg(format!("-Wl,-rpath,{}", target_profile_dir.display()));

    let exact_cmd = format!(
        "{compiler} -std=c11 -Wall -Wextra -Werror -I {} {} {} -o {}",
        include_dir.display(),
        c_src.display(),
        link_file.display(),
        out_bin.display()
    );
    let compile_out = compile_cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to invoke C compiler ({exact_cmd}): {e}"));
    assert!(
        compile_out.status.success(),
        "C11 compilation failed ({exact_cmd}):\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let mut run_cmd = Command::new(&out_bin);
    #[cfg(target_os = "windows")]
    {
        let existing_path = std::env::var_os("PATH").unwrap_or_default();
        let mut new_path = target_profile_dir.as_os_str().to_os_string();
        new_path.push(";");
        new_path.push(existing_path);
        run_cmd.env("PATH", new_path);
    }
    let run_out = run_cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to run compiled C11 smoke binary ({}): {e}", out_bin.display()));
    let _ = std::fs::remove_file(&out_bin);
    assert!(
        run_out.status.success(),
        "compiled C11 smoke test failed (exit {:?}; compiled via `{exact_cmd}`):\nstdout: {}\nstderr: {}",
        run_out.status.code(),
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        stdout.contains("NEXUS_C_SMOKE_OK"),
        "expected NEXUS_C_SMOKE_OK marker in C smoke output, got:\n{stdout}"
    );
}
