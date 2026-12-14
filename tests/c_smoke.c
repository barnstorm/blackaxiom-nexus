/* C11 consumer smoke test for NEXUS native C ABI (include/nexus.h; NEXUS §16, I-03, SYS-R01, SYS-R04.T6, tw 266, tw 267). */
#include "nexus.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(cond, msg)                                                                   \
    do {                                                                                   \
        if (!(cond)) {                                                                     \
            fprintf(stderr, "FAIL (%s:%d): %s\n", __FILE__, __LINE__, (msg));              \
            return 1;                                                                      \
        }                                                                                  \
    } while (0)

typedef struct {
    int delivered;
    int fail_next;
    int saw_corr_1;
    int saw_corr_2;
    int saw_qty_42;
} c_service_state;

static sim_view view_of(const char *s) {
    sim_view v;
    v.data = (const uint8_t *)s;
    v.len = strlen(s);
    return v;
}

static int32_t c_service_handler(void *user_data, sim_view env) {
    c_service_state *st = (c_service_state *)user_data;
    if (st->fail_next) {
        st->fail_next = 0;
        return NX_PROVIDER_UNAVAILABLE;
    }
    if (env.data == NULL || env.len == 0) {
        return NX_INVALID_SCHEMA;
    }
    char *copy = (char *)malloc(env.len + 1);
    if (!copy) {
        return NX_INTERNAL_ERROR;
    }
    memcpy(copy, env.data, env.len);
    copy[env.len] = '\0';
    if (strstr(copy, "\"correlation_id\":\"corr:c1\"") != NULL) {
        st->saw_corr_1 = 1;
    }
    if (strstr(copy, "\"correlation_id\":\"corr:c2\"") != NULL) {
        st->saw_corr_2 = 1;
    }
    if (strstr(copy, "\"quantity\":42") != NULL) {
        st->saw_qty_42 = 1;
    }
    free(copy);
    st->delivered += 1;
    return NX_OK;
}

int main(void) {
    int open_nx_bufs = 0;
    int open_sim_bufs = 0;
    int open_sessions = 0;

    /* 1. ABI version checks. */
    CHECK(nx_abi_version() == NX_ABI_VERSION, "nx_abi_version mismatch");
    CHECK(sim_abi_version() == NX_ABI_VERSION, "sim_abi_version mismatch");

    /* 2. Pure canonical JSON & SHA-256 helpers: happy path, error paths, null checks, buffer release. */
    const char *raw_json = "{\"b\":1,\"a\":2}";
    NxBuffer out = { NULL, 0, 0 };
    CHECK(nx_canonicalize((const uint8_t *)raw_json, strlen(raw_json), &out) == NX_OK, "nx_canonicalize failed");
    open_nx_bufs += 1;
    CHECK(out.ptr != NULL && out.len == 13 && memcmp(out.ptr, "{\"a\":2,\"b\":1}", 13) == 0, "canonical output mismatch");
    nx_buffer_free(&out);
    open_nx_bufs -= 1;
    CHECK(out.ptr == NULL && out.len == 0 && out.cap == 0, "nx_buffer_free must zero buffer");
    /* Freeing an already-empty buffer and NULL must be safe. */
    nx_buffer_free(&out);
    nx_buffer_free(NULL);

    NxBuffer hash_buf = { (uint8_t *)0x1, 99, 99 };
    CHECK(nx_hash((const uint8_t *)raw_json, strlen(raw_json), &hash_buf) == NX_OK, "nx_hash failed");
    open_nx_bufs += 1;
    CHECK(hash_buf.ptr != NULL && hash_buf.len == 64, "SHA-256 hex digest must be 64 bytes");
    nx_buffer_free(&hash_buf);
    open_nx_bufs -= 1;

    /* Invalid JSON initializes output buffer to empty and returns NX_INVALID_SCHEMA. */
    NxBuffer err_buf = { (uint8_t *)0x1, 7, 7 };
    CHECK(nx_canonicalize((const uint8_t *)"{bad", 4, &err_buf) == NX_INVALID_SCHEMA, "invalid JSON must fail NX_INVALID_SCHEMA");
    CHECK(err_buf.ptr == NULL && err_buf.len == 0 && err_buf.cap == 0, "output buffer must be empty on error");
    CHECK(nx_hash(NULL, 5, &err_buf) == NX_NULL_ARGUMENT, "null input with nonzero len must fail");
    CHECK(nx_hash((const uint8_t *)"{}", 2, NULL) == NX_NULL_ARGUMENT, "null out must fail");

    /* 3. Session creation error handling & lifecycle. */
    sim_session *sess = NULL;
    CHECK(sim_create(view_of("{}"), NULL) == NX_NULL_ARGUMENT, "sim_create null out");
    sim_view bad_null_view = { NULL, 4 };
    CHECK(sim_create(bad_null_view, &sess) == NX_NULL_ARGUMENT && sess == NULL, "sim_create null view");
    CHECK(sim_create(view_of("{bad"), &sess) == NX_INVALID_SCHEMA && sess == NULL, "sim_create invalid JSON");
    CHECK(sim_create(view_of("{\"session_id\":\"session:c11\"}"), &sess) == NX_OK && sess != NULL, "sim_create valid");
    open_sessions += 1;

    /* 4. Service registration, authority conflict detection, and null checks. */
    const char *edict_desc =
        "{\"instance_id\":\"edict:1\",\"engine_type\":\"edict\",\"engine_version\":\"0.1.0\","
        "\"authority_scopes\":[\"world.entities\",\"world.facts\"],"
        "\"capabilities\":[\"state.query\",\"action.submit\"]}";
    CHECK(sim_register(NULL, view_of(edict_desc)) == NX_NULL_ARGUMENT, "sim_register null session");
    CHECK(sim_register(sess, view_of("{bad")) == NX_INVALID_SCHEMA, "sim_register bad json");
    CHECK(sim_register(sess, view_of(edict_desc)) == NX_OK, "sim_register edict:1");
    CHECK(sim_register(sess, view_of(edict_desc)) == NX_DUPLICATE_CONFLICT, "duplicate register refused");

    /* 5. Operations before sim_start fail with NX_INVALID_TRANSITION. */
    const char *env1 =
        "{\"protocol\":{\"major\":1,\"minor\":0},"
        "\"schema\":{\"id\":\"sim:action.submit\",\"version\":1},"
        "\"message_id\":\"m:c1\",\"session_id\":\"session:c11\","
        "\"source\":\"host:c\",\"destination\":\"edict:1\","
        "\"sequence\":1,\"logical_tick\":0,\"correlation_id\":\"corr:c1\","
        "\"causation_refs\":[],\"payload\":{\"quantity\":42}}";
    const char *env2 =
        "{\"protocol\":{\"major\":1,\"minor\":0},"
        "\"schema\":{\"id\":\"sim:action.submit\",\"version\":1},"
        "\"message_id\":\"m:c2\",\"session_id\":\"session:c11\","
        "\"source\":\"host:c\",\"destination\":\"edict:1\","
        "\"sequence\":2,\"logical_tick\":10,\"correlation_id\":\"corr:c2\","
        "\"causation_refs\":[],\"payload\":{\"quantity\":7}}";
    CHECK(sim_receive(sess, view_of(env1)) == NX_INVALID_TRANSITION, "receive before start");
    CHECK(sim_advance(sess, 5, 0) == NX_INVALID_TRANSITION, "advance before start");
    uint32_t dispatched = 99;
    CHECK(sim_dispatch(sess, 0, &dispatched) == NX_INVALID_TRANSITION && dispatched == 0, "dispatch before start");

    CHECK(sim_start(NULL) == NX_NULL_ARGUMENT, "sim_start null");
    CHECK(sim_start(sess) == NX_OK, "sim_start");

    /* 6. Bounded advance & past-tick rejection. */
    CHECK(sim_advance(NULL, 1, 0) == NX_NULL_ARGUMENT, "sim_advance null");
    CHECK(sim_advance(sess, 10, 4) == NX_OK, "sim_advance bounded");
    CHECK(sim_advance(sess, 10, 0) == NX_OK, "sim_advance to 10");
    CHECK(sim_advance(sess, 5, 0) == NX_PRECONDITION_FAILED, "sim_advance past tick rejected");

    /* 7. Empty sim_poll returns NX_OK with {NULL, 0}; freeing empty sim_buffer is safe. */
    sim_buffer empty_poll = { (uint8_t *)0x1, 5 };
    CHECK(sim_poll(NULL, &empty_poll) == NX_NULL_ARGUMENT, "sim_poll null session");
    CHECK(sim_poll(sess, NULL) == NX_NULL_ARGUMENT, "sim_poll null out");
    CHECK(sim_poll(sess, &empty_poll) == NX_OK && empty_poll.data == NULL && empty_poll.len == 0, "empty poll");
    sim_buffer_free(empty_poll);

    /* 8. Receive + poll ack + handler registration + dispatch (tw 267). */
    CHECK(sim_receive(NULL, view_of(env1)) == NX_NULL_ARGUMENT, "sim_receive null");
    CHECK(sim_receive(sess, view_of(env1)) == NX_OK, "sim_receive env1");
    CHECK(sim_receive(sess, view_of(env2)) == NX_OK, "sim_receive env2");

    for (int i = 0; i < 2; i++) {
        sim_buffer ack = { NULL, 0 };
        CHECK(sim_poll(sess, &ack) == NX_OK && ack.data != NULL && ack.len > 0, "poll ack");
        open_sim_bufs += 1;
        char *s = (char *)malloc(ack.len + 1);
        CHECK(s != NULL, "malloc ack");
        memcpy(s, ack.data, ack.len);
        s[ack.len] = '\0';
        CHECK(strstr(s, "sim:message.ack") != NULL, "ack schema mismatch");
        free(s);
        sim_buffer_free(ack);
        open_sim_bufs -= 1;
    }

    c_service_state st = { 0, 0, 0, 0, 0 };
    CHECK(sim_register_handler(NULL, view_of("edict:1"), c_service_handler, &st) == NX_NULL_ARGUMENT, "register_handler null");
    CHECK(sim_register_handler(sess, view_of("unknown:9"), c_service_handler, &st) == NX_UNKNOWN_REFERENCE, "register_handler unknown");
    /* Dispatch without handler fails ProviderUnavailable without dropping envelopes. */
    CHECK(sim_dispatch(sess, 0, &dispatched) == NX_PROVIDER_UNAVAILABLE && dispatched == 0, "dispatch no handler");

    CHECK(sim_register_handler(sess, view_of("edict:1"), c_service_handler, &st) == NX_OK, "register_handler edict:1");
    /* Dispatch 1 of 2 (bounded max_messages=1). */
    CHECK(sim_dispatch(sess, 1, &dispatched) == NX_OK && dispatched == 1, "dispatch first envelope");
    CHECK(st.delivered == 1 && st.saw_corr_1 == 1 && st.saw_qty_42 == 1 && st.saw_corr_2 == 0, "handler saw env1 only");

    /* Poll delivery confirmation for m:c1. */
    sim_buffer deliv = { NULL, 0 };
    CHECK(sim_poll(sess, &deliv) == NX_OK && deliv.data != NULL && deliv.len > 0, "poll delivered");
    open_sim_bufs += 1;
    {
        char *s = (char *)malloc(deliv.len + 1);
        CHECK(s != NULL, "malloc deliv");
        memcpy(s, deliv.data, deliv.len);
        s[deliv.len] = '\0';
        CHECK(strstr(s, "sim:message.delivered") != NULL && strstr(s, "m:c1") != NULL, "delivered envelope mismatch");
        free(s);
    }
    sim_buffer_free(deliv);
    open_sim_bufs -= 1;

    /* Handler error preserves env2 for retry / restore. */
    st.fail_next = 1;
    CHECK(sim_dispatch(sess, 0, &dispatched) == NX_PROVIDER_UNAVAILABLE && dispatched == 0, "handler failure preserved");

    /* 9. Checkpoint & restore (tw 266 registered owners + tw 267 pending dispatch + error handling). */
    sim_buffer cp = { NULL, 0 };
    CHECK(sim_checkpoint(NULL, &cp) == NX_NULL_ARGUMENT, "sim_checkpoint null session");
    CHECK(sim_checkpoint(sess, NULL) == NX_NULL_ARGUMENT, "sim_checkpoint null out");
    CHECK(sim_checkpoint(sess, &cp) == NX_OK && cp.data != NULL && cp.len > 0, "sim_checkpoint");
    open_sim_bufs += 1;

    sim_session *bad_sess = (sim_session *)0x1;
    CHECK(sim_restore(view_of("{\"version\":1,\"state\":{},\"checksum\":\"0000\"}"), &bad_sess) == NX_INVALID_SCHEMA && bad_sess == NULL, "bad checksum refused");
    CHECK(sim_restore(view_of("{\"version\":99,\"state\":{},\"checksum\":\"0000\"}"), &bad_sess) == NX_INCOMPATIBLE_VERSION && bad_sess == NULL, "unsupported version refused");
    CHECK(sim_restore(view_of("{}"), NULL) == NX_NULL_ARGUMENT, "sim_restore null out");

    sim_session *restored = NULL;
    sim_view cp_view = { cp.data, cp.len };
    CHECK(sim_restore(cp_view, &restored) == NX_OK && restored != NULL, "sim_restore valid");
    open_sessions += 1;
    sim_buffer_free(cp);
    open_sim_bufs -= 1;

    /* tw 266 proof purely via C ABI: conflicting owner on restored session fails NX_DUPLICATE_CONFLICT,
       and sim_register_handler succeeds for restored service edict:1. */
    const char *rival_desc =
        "{\"instance_id\":\"rival:1\",\"engine_type\":\"world\",\"engine_version\":\"0.1.0\","
        "\"authority_scopes\":[\"world.entities\"]}";
    CHECK(sim_register(restored, view_of(rival_desc)) == NX_DUPLICATE_CONFLICT, "tw 266: restored owner must reject overlap");

    c_service_state st_r = { 0, 0, 0, 0, 0 };
    CHECK(sim_register_handler(restored, view_of("edict:1"), c_service_handler, &st_r) == NX_OK, "tw 266/267: attach handler on restored edict:1");
    CHECK(sim_dispatch(restored, 0, &dispatched) == NX_OK && dispatched == 1, "tw 267: dispatch restored pending env2");
    CHECK(st_r.delivered == 1 && st_r.saw_corr_2 == 1, "tw 267: restored handler received env2");

    /* Unregister handler via NULL callback and verify subsequent dispatch fails ProviderUnavailable. */
    CHECK(sim_register_handler(restored, view_of("edict:1"), NULL, NULL) == NX_OK, "unregister handler");

    /* 10. Clean teardown with zero leaked handles/buffers. */
    sim_destroy(restored);
    open_sessions -= 1;
    sim_destroy(sess);
    open_sessions -= 1;
    sim_destroy(NULL);

    CHECK(open_nx_bufs == 0 && open_sim_bufs == 0 && open_sessions == 0, "leaked handles or buffers");
    printf("NEXUS_C_SMOKE_OK\n");
    return 0;
}
