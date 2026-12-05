/*
 * Browser apps (D-042): minting a browser client secret, which a web page
 * sends as its key to call one model alias through the gateway's Gemini API
 * endpoints, so the page never holds a gateway key. The mint uses client.c's
 * transport, with its retries, deadline and cancellation, and sends no
 * Idempotency-Key: a retried mint only makes another secret.
 */
#include "objects.h"

#include <stdio.h>
#include <string.h>

#define BROWSER_SECRETS_PATH "/api/inference/v1/client_secrets"
#define MAX_SECRET_BYTES ((size_t)64 << 10)

struct gw_browser_secret {
    char *value;
    int64_t expires_at;
    char *model;
    char *origin;
    char *request_id;
};

static void clear_error(gw_error **error) {
    if (error) {
        *error = NULL;
    }
}

GW_API void gw_browser_secret_free(gw_browser_secret *secret) {
    if (secret) {
        if (secret->value) {
            memset(secret->value, 0, strlen(secret->value));
        }
        gw_free(secret->value);
        gw_free(secret->model);
        gw_free(secret->origin);
        gw_free(secret->request_id);
        gw_free(secret);
    }
}

GW_API const char *gw_browser_secret_value(const gw_browser_secret *secret) {
    return secret ? secret->value : NULL;
}
GW_API int64_t gw_browser_secret_expires_at(const gw_browser_secret *secret) {
    return secret ? secret->expires_at : 0;
}
GW_API const char *gw_browser_secret_model(const gw_browser_secret *secret) {
    return secret ? secret->model : NULL;
}
GW_API const char *gw_browser_secret_origin(const gw_browser_secret *secret) {
    return secret ? secret->origin : NULL;
}
GW_API const char *gw_browser_secret_request_id(const gw_browser_secret *secret) {
    return secret ? secret->request_id : NULL;
}

/** Read {value, expires_at, model, origin (a string or null)}; NULL with *status and `message` set on failure. */
static gw_browser_secret *secret_parse(const gw_http_response *response, gw_status *status, char *message,
                                       size_t size) {
    yyjson_read_err read_error;
    yyjson_doc *doc = yyjson_read_opts(response->body.data ? response->body.data : (char *)"",
                                       response->body.length, YYJSON_READ_NOFLAG, gw_json_allocator(), &read_error);
    if (!doc) {
        if (read_error.code == YYJSON_READ_ERROR_MEMORY_ALLOCATION) {
            *status = GW_E_NOMEM;
            snprintf(message, size, "out of memory");
        } else {
            *status = GW_E_DECODE;
            snprintf(message, size, "the response is not JSON: %s at %zu", read_error.msg, read_error.pos);
        }
        return NULL;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *value = yyjson_obj_get(root, "value");
    yyjson_val *expires_at = yyjson_obj_get(root, "expires_at");
    yyjson_val *model = yyjson_obj_get(root, "model");
    yyjson_val *origin = yyjson_obj_get(root, "origin");
    const char *problem = NULL;
    if (!yyjson_is_obj(root)) {
        problem = "the browser client secret is not an object";
    } else if (!yyjson_is_str(value)) {
        problem = "value must be a string";
    } else if (!yyjson_is_int(expires_at) ||
               (yyjson_is_uint(expires_at) && yyjson_get_uint(expires_at) > (uint64_t)INT64_MAX)) {
        problem = "expires_at must be an integer";
    } else if (!yyjson_is_str(model)) {
        problem = "model must be a string";
    } else if (!yyjson_is_str(origin) && !yyjson_is_null(origin)) {
        problem = "origin must be a string or null";
    }
    if (problem) {
        yyjson_doc_free(doc);
        *status = GW_E_DECODE;
        snprintf(message, size, "%s", problem);
        return NULL;
    }
    bool has_origin = yyjson_is_str(origin);
    gw_browser_secret *secret = gw_calloc(1, sizeof *secret);
    if (secret) {
        secret->value = gw_strndup(yyjson_get_str(value), yyjson_get_len(value));
        secret->model = gw_strndup(yyjson_get_str(model), yyjson_get_len(model));
        if (has_origin) {
            secret->origin = gw_strndup(yyjson_get_str(origin), yyjson_get_len(origin));
        }
        secret->expires_at = yyjson_is_sint(expires_at) ? yyjson_get_sint(expires_at)
                                                        : (int64_t)yyjson_get_uint(expires_at);
        if (response->request_id) {
            secret->request_id = gw_strdup(response->request_id);
        }
    }
    yyjson_doc_free(doc);
    if (!secret || !secret->value || !secret->model || (has_origin && !secret->origin) ||
        (response->request_id && !secret->request_id)) {
        gw_browser_secret_free(secret);
        *status = GW_E_NOMEM;
        snprintf(message, size, "out of memory");
        return NULL;
    }
    return secret;
}

GW_API gw_status gw_browser_client_secret(gw_client *client, const char *model, const char *origin, int expires_in,
                                          const char *user, const gw_call_options *options, gw_browser_secret **out,
                                          gw_error **error) {
    clear_error(error);
    if (out) {
        *out = NULL;
    }
    if (!client || !model || !out) {
        return gw_fail(error, GW_E_CONFIG, "client, model and out are required");
    }
    if (!*model) {
        return gw_fail(error, GW_E_CONFIG, "model must not be empty");
    }
    if (origin && !*origin) {
        return gw_fail(error, GW_E_CONFIG, "origin must not be empty (NULL sends none)");
    }
    if (expires_in < 0) {
        return gw_fail(error, GW_E_CONFIG, "expires_in is 60 to 3600 seconds, or 0 for the gateway's 600");
    }
    yyjson_mut_doc *doc = yyjson_mut_doc_new(gw_json_allocator());
    yyjson_mut_val *root = doc ? yyjson_mut_obj(doc) : NULL;
    bool built = root && yyjson_mut_obj_add_strcpy(doc, root, "model", model) &&
                 (!origin || yyjson_mut_obj_add_strcpy(doc, root, "origin", origin)) &&
                 (expires_in == 0 || yyjson_mut_obj_add_int(doc, root, "expires_in", expires_in)) &&
                 (!user || yyjson_mut_obj_add_strcpy(doc, root, "user", user));
    size_t length = 0;
    char *json = NULL;
    if (built) {
        yyjson_mut_doc_set_root(doc, root);
        json = yyjson_mut_write_opts(doc, YYJSON_WRITE_NOFLAG, gw_json_allocator(), &length, NULL);
    }
    yyjson_mut_doc_free(doc);
    if (!json) {
        return gw_fail(error, GW_E_NOMEM, "could not serialize the request");
    }
    gw_http_request spec = {
        .get = false,
        .path = BROWSER_SECRETS_PATH,
        .body = json,
        .body_length = length,
        .content_type = "application/json",
        .idempotent = false,
        .limit = MAX_SECRET_BYTES,
    };
    gw_http_response response;
    gw_status status = gw_http_send(client, &spec, options, &response, error);
    gw_free(json);
    if (status == GW_OK) {
        char message[256];
        *out = secret_parse(&response, &status, message, sizeof message);
        if (status != GW_OK) {
            gw_fail(error, status, "%s", message);
        }
    }
    if (response.body.data) {
        memset(response.body.data, 0, response.body.length); /* the secret, in clear */
    }
    gw_http_response_free(&response);
    return status;
}
