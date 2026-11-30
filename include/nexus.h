#ifndef BLACKAXIOM_NEXUS_H
#define BLACKAXIOM_NEXUS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Status codes */
#define NX_ABI_VERSION   1u
#define NX_OK            0
#define NX_PANIC         98
#define NX_NULL_ARGUMENT 100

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

uint32_t sim_abi_version(void);
int32_t  sim_create(sim_view config, sim_session **out);
int32_t  sim_register(sim_session *s, sim_view descriptor);
int32_t  sim_start(sim_session *s);
int32_t  sim_receive(sim_session *s, sim_view message);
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
