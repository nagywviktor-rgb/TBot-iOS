#include <stdbool.h>
#include <stdint.h>

// Inputs are borrowed UTF-8 C strings valid for the duration of the call.
// Every non-null result of tbot_call or tbot_web_next is owned by the caller.
// Copy the result, then pass that exact pointer to tbot_free once. A null
// tbot_web_next means no pending browser work. Never use free() or modify it.
// Both tbot_call and tbot_web_wait may block. Keep them off the main thread.
bool tbot_start(const char *root);
char *tbot_call(const char *path, const char *json);
char *tbot_web_next(void);
uint64_t tbot_web_revision(void);
void tbot_web_wait(uint64_t revision);
void tbot_web_wake(void);
bool tbot_web_active(uint64_t id);
void tbot_web_verifying(uint64_t id, bool active);
void tbot_web_fail_retry(uint64_t id, int32_t code, const char *retry_after);
void tbot_web_use_session(const char *source);
void tbot_web_finish(uint64_t id, const char *result);
void tbot_web_fail(uint64_t id, int32_t code);
void tbot_free(char *result);
