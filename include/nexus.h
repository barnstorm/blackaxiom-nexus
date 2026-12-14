#ifndef BLACKAXIOM_NEXUS_H
#define BLACKAXIOM_NEXUS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * BlackAxiom NEXUS Native C11 ABI (NEXUS §16, I-03).
 *
 * Calling convention: standard C (`extern "C"`), standard C struct alignment.
 * Null handling: required pointer arguments fail with NX_NULL_ARGUMENT (100) and
 *   initialize output handles/buffers to NULL/{NULL, 0}. Freeing empty buffers or
 *   passing NULL to nx_buffer_free / sim_destroy is a safe no-op.
 * Ownership: input views (sim_view) are borrowed for the duration of the call;
 *   NxBuffer must be released via nx_buffer_free; SimBuffer via sim_buffer_free;
 *   sim_session handles via sim_destroy.
 * Panic isolation: Rust panics never unwind across the ABI (return NX_PANIC).
 * Thread safety: serialize mutating calls per sim_session; independent sessions
 *   may run concurrently across threads.
 */

/* ABI version and fixed-width status codes (0 = OK; 1..15, 99 match ErrorCode::abi_status) */
#define NX_ABI_VERSION          1u
#define NX_OK                   0
#define NX_INVALID_SCHEMA       1
#define NX_UNKNOWN_REFERENCE    2
#define NX_NOT_AUTHORISED       3
#define NX_PRECONDITION_FAILED  4
#define NX_INSUFFICIENT_RESOURCE 5
#define NX_REVISION_CONFLICT    6
#define NX_DUPLICATE_CONFLICT   7
#define NX_INVALID_TRANSITION   8
#define NX_INCOMPATIBLE_VERSION 9
#define NX_WORK_LIMIT_REACHED   10
#define NX_STALE_CURSOR         11
#define NX_HISTORY_GAP          12
#define NX_PROVIDER_UNAVAILABLE 13
#define NX_MISSING_CAPABILITY   14
#define NX_UNSUPPORTED          15
#define NX_PANIC                98
#define NX_INTERNAL_ERROR       99
#define NX_NULL_ARGUMENT        100

/* Pure canonical JSON / hashing helpers */
typedef struct {
    uint8_t *ptr;
    size_t len;
    size_t cap;
} NxBuffer;

uint32_t nx_abi_version(void);
int32_t  nx_canonicalize(const uint8_t *input, size_t len, NxBuffer *out);
int32_t  nx_hash(const uint8_t *input, size_t len, NxBuffer *out);
void     nx_buffer_free(NxBuffer *buf);

/* Spec 16: Versioned C Session ABI */
typedef struct sim_session sim_session;

typedef struct {
    const uint8_t *data;
    size_t len;
} sim_view;

typedef struct {
    uint8_t *data;
    size_t len;
} sim_buffer;

/*
 * Service message handler callback for sim_register_handler / sim_dispatch.
 * Receives the registered service's opaque user_data and a canonical JSON Envelope view.
 * Returning NX_OK acknowledges delivery; returning any non-zero status code preserves
 * the envelope in the pending dispatch queue without silent loss.
 * The callback must not retain envelope.data after returning.
 */
typedef int32_t (*sim_message_handler)(void *user_data, sim_view envelope);

uint32_t sim_abi_version(void);
int32_t  sim_create(sim_view config, sim_session **out);
int32_t  sim_register(sim_session *s, sim_view descriptor);
int32_t  sim_register_handler(sim_session *s, sim_view instance_id, sim_message_handler handler, void *user_data);
int32_t  sim_start(sim_session *s);
int32_t  sim_receive(sim_session *s, sim_view message);
int32_t  sim_dispatch(sim_session *s, uint32_t max_messages, uint32_t *out_dispatched);
int32_t  sim_poll(sim_session *s, sim_buffer *out);
int32_t  sim_advance(sim_session *s, int64_t target, uint32_t budget);
int32_t  sim_checkpoint(sim_session *s, sim_buffer *out);
int32_t  sim_restore(sim_view checkpoint, sim_session **out);
void     sim_destroy(sim_session *s);
void     sim_buffer_free(sim_buffer buffer);

#ifdef __cplusplus
}
#endif

#endif /* BLACKAXIOM_NEXUS_H */
