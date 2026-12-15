#ifndef WHISPERBOOK_CONDUCTOR_H
#define WHISPERBOOK_CONDUCTOR_H

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Whisperbook Conductor v2.0.0 C ABI (Contracts v2.0, ADR 0023/0025/0026).
 *
 * All inputs are borrowed UTF-8 NUL-terminated strings; every returned char*
 * is heap-allocated by this library and must be released exactly once via
 * wb_conductor_free(). */

typedef void (*wb_conductor_event_cb)(const char *event_json, void *user_data);
typedef bool (*wb_conductor_cancel_cb)(void *user_data);

/* Local book authority call (conductor-local-call.schema.json v2):
 * request:  {"schema_version":2,"action":"observe","book_id":"b","cursor":0}
 *           (supports describe, execute, command, observe, work, head, page,
 *            command_bounded, forget_book, referenced_digests, compact_book)
 * response: {"ok":true,"result":...} or {"ok":false,"error":...}. */
char *wb_conductor_call(const char *db_path, const char *request_json);

/* Uniform Contracts v2.0 processor interface (for in-process host/companion execution): */
char *wb_conductor_describe(void);
char *wb_conductor_execute(const char *invocation_json, const char *store_path);
char *wb_conductor_call_with_events(
    const char *invocation_json,
    const char *store_path,
    wb_conductor_event_cb event_cb,
    wb_conductor_cancel_cb cancel_cb,
    void *user_data
);

void wb_conductor_free(char *response_json);

#ifdef __cplusplus
}
#endif
#endif
