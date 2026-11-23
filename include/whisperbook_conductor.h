#ifndef WHISPERBOOK_CONDUCTOR_H
#define WHISPERBOOK_CONDUCTOR_H
#ifdef __cplusplus
extern "C" {
#endif
/* v1 UTF-8 JSON boundary. Inputs are borrowed until return; output is owned.
 * request: {"schema_version":1,"action":"observe","book_id":"b","cursor":0}
 * response: {"ok":true,"result":...} or {"ok":false,"error":...}.
 * Host housekeeping (conductor.forget_book.v1): {"action":"forget_book","book_id":"b"}
 * forgets one book's rows; {"action":"referenced_digests"} lists every digest
 * the remaining rows name. The artifact store is the host's to reclaim.
 * db_path and store_path are host-local configuration, never portable requests.
 * Free each returned pointer once using this library's allocator function. */
char *wb_conductor_call(const char *db_path, const char *request_json);
void wb_conductor_free(char *response_json);
#ifdef __cplusplus
}
#endif
#endif
