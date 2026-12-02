/*
 * Realtime voice (D-039): minting a client secret, and the WebSocket URL and
 * subprotocols a session opens with. The session itself is any WebSocket
 * library's; this library speaks HTTP only. The mint uses client.c's
 * transport, with its retries, deadline and cancellation, and sends no
 * Idempotency-Key: a retried mint only makes another secret.
 */
#include "objects.h"

#include <stdio.h>
#include <string.h>

#define CLIENT_SECRETS_PATH "/api/inference/v1/realtime/client_secrets"
#define REALTIME_PATH "/api/inference/v1/realtime"
#define SECRET_PROTOCOL_PREFIX "gateway-client-secret."
#define MAX_SECRET_BYTES ((size_t)64 << 10)

struct gw_realtime_secret {
    char *value;
    int64_t expires_at;
    char *model;
    char *request_id;
};

static void clear_error(gw_error **error) {
    if (error) {
        *error = NULL;
    }
}

GW_API void gw_string_free(char *text) { gw_free(text); }

GW_API void gw_realtime_secret_free(gw_realtime_secret *secret) {
    if (secret) {
        if (secret->value) {
            memset(secret->value, 0, strlen(secret->value));
        }
        gw_free(secret->value);
        gw_free(secret->model);
        gw_free(secret->request_id);
        gw_free(secret);
    }
}

GW_API const char *gw_realtime_secret_value(const gw_realtime_secret *secret) {
    return secret ? secret->value : NULL;
}
GW_API int64_t gw_realtime_secret_expires_at(const gw_realtime_secret *secret) {
    return secret ? secret->expires_at : 0;
}
GW_API const char *gw_realtime_secret_model(const gw_realtime_secret *secret) {
    return secret ? secret->model : NULL;
}
GW_API const char *gw_realtime_secret_request_id(const gw_realtime_secret *secret) {
    return secret ? secret->request_id : NULL;
}

/** Read {value, expires_at, model}; NULL with *status and `message` set on failure. */
static gw_realtime_secret *secret_parse(const gw_http_response *response, gw_status *status, char *message,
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
    const char *problem = NULL;
    if (!yyjson_is_obj(root)) {
        problem = "the client secret is not an object";
    } else if (!yyjson_is_str(value)) {
        problem = "value must be a string";
    } else if (!yyjson_is_int(expires_at) ||
               (yyjson_is_uint(expires_at) && yyjson_get_uint(expires_at) > (uint64_t)INT64_MAX)) {
        problem = "expires_at must be an integer";
    } else if (!yyjson_is_str(model)) {
        problem = "model must be a string";
    }
    if (problem) {
        yyjson_doc_free(doc);
        *status = GW_E_DECODE;
        snprintf(message, size, "%s", problem);
        return NULL;
    }
    gw_realtime_secret *secret = gw_calloc(1, sizeof *secret);
    if (secret) {
        secret->value = gw_strndup(yyjson_get_str(value), yyjson_get_len(value));
        secret->model = gw_strndup(yyjson_get_str(model), yyjson_get_len(model));
        secret->expires_at = yyjson_is_sint(expires_at) ? yyjson_get_sint(expires_at)
                                                        : (int64_t)yyjson_get_uint(expires_at);
        if (response->request_id) {
            secret->request_id = gw_strdup(response->request_id);
        }
    }
    yyjson_doc_free(doc);
    if (!secret || !secret->value || !secret->model || (response->request_id && !secret->request_id)) {
        gw_realtime_secret_free(secret);
        *status = GW_E_NOMEM;
        snprintf(message, size, "out of memory");
        return NULL;
    }
    return secret;
}

GW_API gw_status gw_realtime_client_secret(gw_client *client, const char *model, int expires_in, const char *user,
                                           const gw_call_options *options, gw_realtime_secret **out,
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
    if (expires_in < 0) {
        return gw_fail(error, GW_E_CONFIG, "expires_in is 10 to 600 seconds, or 0 for the gateway's 60");
    }
    yyjson_mut_doc *doc = yyjson_mut_doc_new(gw_json_allocator());
    yyjson_mut_val *root = doc ? yyjson_mut_obj(doc) : NULL;
    bool built = root && yyjson_mut_obj_add_strcpy(doc, root, "model", model) &&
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
        .path = CLIENT_SECRETS_PATH,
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

static bool unreserved(unsigned char c) {
    return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '-' || c == '.' ||
           c == '_' || c == '~';
}

GW_API char *gw_realtime_url(const gw_client *client, const char *model) {
    const char *base = client ? gw_client_base_url(client) : NULL;
    if (!base || !model || !*model) {
        return NULL;
    }
    const char *rest;
    const char *scheme;
    if (strncmp(base, "https://", 8) == 0) {
        scheme = "wss://";
        rest = base + 8;
    } else if (strncmp(base, "http://", 7) == 0) {
        scheme = "ws://";
        rest = base + 7;
    } else {
        return NULL;
    }
    size_t model_length = strlen(model);
    size_t size = strlen(scheme) + strlen(rest) + sizeof REALTIME_PATH + sizeof "?model=" + 3 * model_length;
    char *url = gw_malloc(size);
    if (!url) {
        return NULL;
    }
    int at = snprintf(url, size, "%s%s%s?model=", scheme, rest, REALTIME_PATH);
    size_t n = at < 0 ? 0 : (size_t)at;
    static const char hex[] = "0123456789ABCDEF";
    for (const unsigned char *c = (const unsigned char *)model; *c; c++) {
        if (unreserved(*c)) {
            url[n++] = (char)*c;
        } else {
            url[n++] = '%';
            url[n++] = hex[*c >> 4];
            url[n++] = hex[*c & 15];
        }
    }
    url[n] = '\0';
    return url;
}

/** A WebSocket subprotocol is an RFC 7230 token: visible ASCII without separators. */
static bool token(const char *text) {
    if (!*text) {
        return false;
    }
    for (const unsigned char *c = (const unsigned char *)text; *c; c++) {
        if (*c <= 0x20 || *c >= 0x7f || strchr("()<>@,;:\\\"/[]?={}", *c)) {
            return false;
        }
    }
    return true;
}

GW_API char *gw_realtime_subprotocols(const char *secret) {
    if (!secret || !token(secret)) {
        return NULL;
    }
    size_t size = sizeof "realtime, " SECRET_PROTOCOL_PREFIX + strlen(secret);
    char *out = gw_malloc(size);
    if (out) {
        snprintf(out, size, "realtime, %s%s", SECRET_PROTOCOL_PREFIX, secret);
    }
    return out;
}
