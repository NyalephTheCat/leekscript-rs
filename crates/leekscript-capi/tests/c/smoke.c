/* C smoke test of leekscript-capi (built and run by tests/capi.rs). */
#include <stdio.h>
#include <string.h>

#include "leekscript.h"

#define CHECK(cond)                                                    \
    do {                                                               \
        if (!(cond)) {                                                 \
            fprintf(stderr, "%s:%d: check failed: %s\n", __FILE__,     \
                    __LINE__, #cond);                                  \
            return 1;                                                  \
        }                                                              \
    } while (0)

int main(void) {
    char *out = NULL;

    /* Run a snippet. */
    CHECK(ls_run("{\"source\": \"var a = [1, 2] return a + [3]\"}", &out) == LS_STATUS_OK);
    CHECK(strstr(out, "\"result\":\"[1, 2, 3]\"") != NULL);
    CHECK(strstr(out, "\"ops\":13") != NULL);
    ls_string_free(out);
    out = NULL;

    /* Diagnostics with positions. */
    CHECK(ls_check("{\"source\": \"return x\"}", &out) == LS_STATUS_OK);
    CHECK(strstr(out, "\"code\":\"UNKNOWN_VARIABLE_OR_FUNCTION\"") != NULL);
    CHECK(strstr(out, "\"line\":1") != NULL);
    ls_string_free(out);
    out = NULL;

    /* Formatting, and its failure on a syntax error. */
    CHECK(ls_format("{\"source\": \"var a=1\"}", &out) == LS_STATUS_OK);
    CHECK(strstr(out, "var a = 1") != NULL);
    ls_string_free(out);
    out = NULL;
    CHECK(ls_format("{\"source\": \"var = 1\"}", &out) == LS_STATUS_FAILED);
    CHECK(out == NULL && ls_last_error() != NULL);

    /* Bad requests and null arguments. */
    CHECK(ls_parse("{\"version\": 9}", &out) == LS_STATUS_BAD_REQUEST);
    CHECK(strstr(ls_last_error(), "version 9") != NULL);
    CHECK(ls_parse(NULL, &out) == LS_STATUS_NULL_ARGUMENT);

    /* A persistent AI: globals persist between turns. */
    LsAi *ai = NULL;
    CHECK(ls_ai_new("{\"source\": \"global n = 0 n++ return n\"}", &ai, &out) == LS_STATUS_OK);
    CHECK(ai != NULL && strstr(out, "\"ok\":true") != NULL);
    ls_string_free(out);
    for (int turn = 1; turn <= 3; turn++) {
        char expected[32];
        snprintf(expected, sizeof expected, "\"result\":\"%d\"", turn);
        CHECK(ls_ai_run_turn(ai, 100000, &out) == LS_STATUS_OK);
        CHECK(strstr(out, expected) != NULL);
        ls_string_free(out);
    }
    ls_ai_free(ai);

    /* A program that does not compile: diagnostics, no AI. */
    CHECK(ls_ai_new("{\"source\": \"return nope\"}", &ai, &out) == LS_STATUS_FAILED);
    CHECK(ai == NULL && strstr(out, "UNKNOWN_VARIABLE_OR_FUNCTION") != NULL);
    ls_string_free(out);

    printf("leekscript-capi smoke: ok (version %s)\n", ls_version());
    return 0;
}
