/* Options and request builders. */
#include "internal.h"
#include "objects.h"

#include <stdint.h>
#include <string.h>

static gw_status replace(char **slot, const char *value) {
    char *copy = NULL;
    if (value) {
        copy = gw_strdup(value);
        if (!copy) {
            return GW_E_NOMEM;
        }
    }
    gw_free(*slot);
    *slot = copy;
    return GW_OK;
}

GW_API gw_client_options *gw_client_options_new(void) {
    gw_client_options *options = gw_calloc(1, sizeof *options);
    if (options) {
        options->max_retries = 2;
        options->timeout_ms = 120000;
    }
    return options;
}

GW_API gw_status gw_client_options_set_base_url(gw_client_options *options, const char *base_url) {
    return options && base_url ? replace(&options->base_url, base_url) : GW_E_CONFIG;
}

GW_API gw_status gw_client_options_set_api_key(gw_client_options *options, const char *api_key) {
    return options && api_key ? replace(&options->api_key, api_key) : GW_E_CONFIG;
}

GW_API gw_status gw_client_options_set_max_retries(gw_client_options *options, int max_retries) {
    if (!options || max_retries < 0) {
        return GW_E_CONFIG;
    }
    options->max_retries = max_retries;
    return GW_OK;
}

GW_API gw_status gw_client_options_set_timeout_ms(gw_client_options *options, int64_t timeout_ms) {
    if (!options || timeout_ms <= 0) {
        return GW_E_CONFIG;
    }
    options->timeout_ms = timeout_ms;
    return GW_OK;
}

GW_API gw_status gw_client_options_set_ca_file(gw_client_options *options, const char *path) {
    return options ? replace(&options->ca_file, path) : GW_E_CONFIG;
}

GW_API gw_status gw_client_options_set_ca_path(gw_client_options *options, const char *path) {
    return options ? replace(&options->ca_path, path) : GW_E_CONFIG;
}

GW_API gw_status gw_client_options_set_sleep(gw_client_options *options, gw_sleep_fn sleep, void *ctx) {
    if (!options) {
        return GW_E_CONFIG;
    }
    options->sleep = sleep;
    options->sleep_ctx = ctx;
    return GW_OK;
}

void gw_client_options_clear(gw_client_options *options) {
    gw_free(options->base_url);
    gw_free(options->api_key);
    gw_free(options->ca_file);
    gw_free(options->ca_path);
}

GW_API void gw_client_options_free(gw_client_options *options) {
    if (options) {
        gw_client_options_clear(options);
        gw_free(options);
    }
}

GW_API gw_call_options *gw_call_options_new(void) { return gw_calloc(1, sizeof(gw_call_options)); }

GW_API gw_status gw_call_options_set_idempotency_key(gw_call_options *options, const char *key) {
    return options ? replace(&options->idempotency_key, key) : GW_E_CONFIG;
}

GW_API gw_status gw_call_options_set_request_id(gw_call_options *options, const char *request_id) {
    return options ? replace(&options->request_id, request_id) : GW_E_CONFIG;
}

GW_API gw_status gw_call_options_set_cancel(gw_call_options *options, gw_cancel *cancel) {
    if (!options) {
        return GW_E_CONFIG;
    }
    options->cancel = cancel;
    return GW_OK;
}

GW_API void gw_call_options_free(gw_call_options *options) {
    if (options) {
        gw_free(options->idempotency_key);
        gw_free(options->request_id);
        gw_free(options);
    }
}

/* Requests keep a yyjson mutable document: the body they serialize to. */

static yyjson_mut_doc *new_body(const char *model, const char *list, yyjson_mut_val **items) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(gw_json_allocator());
    if (!doc) {
        return NULL;
    }
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    *items = yyjson_mut_arr(doc);
    if (!root || !*items || !yyjson_mut_obj_add_strcpy(doc, root, "model", model) ||
        !yyjson_mut_obj_add_val(doc, root, list, *items)) {
        yyjson_mut_doc_free(doc);
        return NULL;
    }
    yyjson_mut_doc_set_root(doc, root);
    return doc;
}

GW_API gw_chat_request *gw_chat_request_new(const char *model) {
    if (!model) {
        return NULL;
    }
    gw_chat_request *request = gw_calloc(1, sizeof *request);
    if (request && !(request->doc = new_body(model, "messages", &request->messages))) {
        gw_free(request);
        return NULL;
    }
    return request;
}

GW_API gw_status gw_chat_request_add_message(gw_chat_request *request, const char *role, const char *content) {
    return gw_chat_request_add_message_n(request, role, content, content ? strlen(content) : 0);
}

GW_API gw_status gw_chat_request_add_message_n(gw_chat_request *request, const char *role, const char *content,
                                               size_t length) {
    if (!request || !role || !content) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *message = yyjson_mut_obj(request->doc);
    if (!message || !yyjson_mut_obj_add_strcpy(request->doc, message, "role", role) ||
        !yyjson_mut_obj_add_strncpy(request->doc, message, "content", content, length) ||
        !yyjson_mut_arr_append(request->messages, message)) {
        return GW_E_NOMEM;
    }
    return GW_OK;
}

static gw_status set_number(gw_chat_request *request, const char *key, yyjson_mut_val *value) {
    yyjson_mut_val *root = yyjson_mut_doc_get_root(request->doc);
    yyjson_mut_obj_remove_key(root, key);
    return value && yyjson_mut_obj_add_val(request->doc, root, key, value) ? GW_OK : GW_E_NOMEM;
}

GW_API gw_status gw_chat_request_set_temperature(gw_chat_request *request, double temperature) {
    if (!request || !(temperature >= 0 && temperature <= 2)) {
        return GW_E_CONFIG;
    }
    return set_number(request, "temperature", yyjson_mut_real(request->doc, temperature));
}

GW_API gw_status gw_chat_request_set_max_tokens(gw_chat_request *request, int max_tokens) {
    if (!request || max_tokens < 1) {
        return GW_E_CONFIG;
    }
    return set_number(request, "max_tokens", yyjson_mut_sint(request->doc, max_tokens));
}

GW_API gw_status gw_chat_request_add_tool(gw_chat_request *request, const char *name, const char *description,
                                          const char *parameters_json) {
    if (!request || !name) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *parameters = NULL;
    if (parameters_json) {
        yyjson_doc *schema = yyjson_read_opts((char *)parameters_json, strlen(parameters_json), YYJSON_READ_NOFLAG,
                                              gw_json_allocator(), NULL);
        if (!schema || !yyjson_is_obj(yyjson_doc_get_root(schema))) {
            yyjson_doc_free(schema);
            return GW_E_CONFIG;
        }
        parameters = yyjson_val_mut_copy(request->doc, yyjson_doc_get_root(schema));
        yyjson_doc_free(schema);
        if (!parameters) {
            return GW_E_NOMEM;
        }
    }
    yyjson_mut_val *root = yyjson_mut_doc_get_root(request->doc);
    yyjson_mut_val *tools = yyjson_mut_obj_get(root, "tools");
    if (!tools) {
        tools = yyjson_mut_arr(request->doc);
        if (!tools || !yyjson_mut_obj_add_val(request->doc, root, "tools", tools)) {
            return GW_E_NOMEM;
        }
    }
    yyjson_mut_val *tool = yyjson_mut_obj(request->doc);
    yyjson_mut_val *function = yyjson_mut_obj(request->doc);
    if (!tool || !function || !yyjson_mut_obj_add_str(request->doc, tool, "type", "function") ||
        !yyjson_mut_obj_add_strcpy(request->doc, function, "name", name) ||
        (description && !yyjson_mut_obj_add_strcpy(request->doc, function, "description", description)) ||
        (parameters && !yyjson_mut_obj_add_val(request->doc, function, "parameters", parameters)) ||
        !yyjson_mut_obj_add_val(request->doc, tool, "function", function) || !yyjson_mut_arr_append(tools, tool)) {
        return GW_E_NOMEM;
    }
    return GW_OK;
}

GW_API gw_status gw_chat_request_set_tool_choice(gw_chat_request *request, const char *mode) {
    if (!request || !mode || (strcmp(mode, "auto") && strcmp(mode, "none") && strcmp(mode, "required"))) {
        return GW_E_CONFIG;
    }
    return set_number(request, "tool_choice", yyjson_mut_strcpy(request->doc, mode));
}

GW_API gw_status gw_chat_request_set_tool_choice_function(gw_chat_request *request, const char *name) {
    if (!request || !name) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *choice = yyjson_mut_obj(request->doc);
    yyjson_mut_val *function = yyjson_mut_obj(request->doc);
    if (!choice || !function || !yyjson_mut_obj_add_str(request->doc, choice, "type", "function") ||
        !yyjson_mut_obj_add_strcpy(request->doc, function, "name", name) ||
        !yyjson_mut_obj_add_val(request->doc, choice, "function", function)) {
        return GW_E_NOMEM;
    }
    return set_number(request, "tool_choice", choice);
}

GW_API gw_status gw_chat_request_set_parallel_tool_calls(gw_chat_request *request, bool parallel) {
    if (!request) {
        return GW_E_CONFIG;
    }
    return set_number(request, "parallel_tool_calls", yyjson_mut_bool(request->doc, parallel));
}

GW_API gw_status gw_chat_request_set_response_format_json_schema(gw_chat_request *request, const char *name,
                                                                 const char *description, const char *schema_json) {
    if (!request || !name || !schema_json) {
        return GW_E_CONFIG;
    }
    yyjson_doc *parsed = yyjson_read_opts((char *)schema_json, strlen(schema_json), YYJSON_READ_NOFLAG,
                                          gw_json_allocator(), NULL);
    if (!parsed || !yyjson_is_obj(yyjson_doc_get_root(parsed))) {
        yyjson_doc_free(parsed);
        return GW_E_CONFIG;
    }
    yyjson_mut_val *schema = yyjson_val_mut_copy(request->doc, yyjson_doc_get_root(parsed));
    yyjson_doc_free(parsed);
    yyjson_mut_val *format = yyjson_mut_obj(request->doc);
    yyjson_mut_val *json_schema = yyjson_mut_obj(request->doc);
    if (!schema || !format || !json_schema || !yyjson_mut_obj_add_str(request->doc, format, "type", "json_schema") ||
        !yyjson_mut_obj_add_strcpy(request->doc, json_schema, "name", name) ||
        (description && !yyjson_mut_obj_add_strcpy(request->doc, json_schema, "description", description)) ||
        !yyjson_mut_obj_add_val(request->doc, json_schema, "schema", schema) ||
        !yyjson_mut_obj_add_val(request->doc, format, "json_schema", json_schema)) {
        return GW_E_NOMEM;
    }
    return set_number(request, "response_format", format);
}

GW_API gw_status gw_chat_request_set_response_format_strict(gw_chat_request *request, bool strict) {
    if (!request) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *format = yyjson_mut_obj_get(yyjson_mut_doc_get_root(request->doc), "response_format");
    yyjson_mut_val *json_schema = yyjson_mut_obj_get(format, "json_schema");
    if (!json_schema) {
        return GW_E_CONFIG;
    }
    yyjson_mut_obj_remove_key(json_schema, "strict");
    return yyjson_mut_obj_add_bool(request->doc, json_schema, "strict", strict) ? GW_OK : GW_E_NOMEM;
}

GW_API gw_status gw_chat_request_set_response_format_text(gw_chat_request *request) {
    if (!request) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *format = yyjson_mut_obj(request->doc);
    if (!format || !yyjson_mut_obj_add_str(request->doc, format, "type", "text")) {
        return GW_E_NOMEM;
    }
    return set_number(request, "response_format", format);
}

GW_API gw_status gw_chat_request_set_reasoning_effort(gw_chat_request *request, const char *effort) {
    static const char *const levels[] = {"none", "minimal", "low", "medium", "high", "xhigh", "max"};
    if (!request) {
        return GW_E_CONFIG;
    }
    if (!effort) {
        yyjson_mut_obj_remove_key(yyjson_mut_doc_get_root(request->doc), "reasoning_effort");
        return GW_OK;
    }
    for (size_t i = 0; i < sizeof levels / sizeof levels[0]; i++) {
        if (strcmp(effort, levels[i]) == 0) {
            return set_number(request, "reasoning_effort", yyjson_mut_str(request->doc, levels[i]));
        }
    }
    return GW_E_CONFIG;
}

GW_API gw_status gw_chat_request_add_tool_call(gw_chat_request *request, const char *id, const char *name,
                                               const char *arguments) {
    if (!request || !id || !name || !arguments) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *message = yyjson_mut_arr_get_last(request->messages);
    const char *role = message ? yyjson_mut_get_str(yyjson_mut_obj_get(message, "role")) : NULL;
    if (!role || strcmp(role, "assistant")) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *calls = yyjson_mut_obj_get(message, "tool_calls");
    if (!calls) {
        calls = yyjson_mut_arr(request->doc);
        if (!calls || !yyjson_mut_obj_add_val(request->doc, message, "tool_calls", calls)) {
            return GW_E_NOMEM;
        }
        /* A message that only calls tools has null content. */
        yyjson_mut_val *content = yyjson_mut_obj_get(message, "content");
        if (yyjson_mut_is_str(content) && yyjson_mut_get_len(content) == 0) {
            yyjson_mut_set_null(content);
        }
    }
    yyjson_mut_val *call = yyjson_mut_obj(request->doc);
    yyjson_mut_val *function = yyjson_mut_obj(request->doc);
    if (!call || !function || !yyjson_mut_obj_add_strcpy(request->doc, call, "id", id) ||
        !yyjson_mut_obj_add_str(request->doc, call, "type", "function") ||
        !yyjson_mut_obj_add_strcpy(request->doc, function, "name", name) ||
        !yyjson_mut_obj_add_strcpy(request->doc, function, "arguments", arguments) ||
        !yyjson_mut_obj_add_val(request->doc, call, "function", function) || !yyjson_mut_arr_append(calls, call)) {
        return GW_E_NOMEM;
    }
    return GW_OK;
}

GW_API gw_status gw_chat_request_add_tool_result(gw_chat_request *request, const char *tool_call_id,
                                                 const char *content) {
    return gw_chat_request_add_tool_result_n(request, tool_call_id, content, content ? strlen(content) : 0);
}

GW_API gw_status gw_chat_request_add_tool_result_n(gw_chat_request *request, const char *tool_call_id,
                                                   const char *content, size_t length) {
    if (!request || !tool_call_id || !content) {
        return GW_E_CONFIG;
    }
    gw_status status = gw_chat_request_add_message_n(request, "tool", content, length);
    if (status != GW_OK) {
        return status;
    }
    yyjson_mut_val *message = yyjson_mut_arr_get_last(request->messages);
    return yyjson_mut_obj_add_strcpy(request->doc, message, "tool_call_id", tool_call_id) ? GW_OK : GW_E_NOMEM;
}

/*
 * The last message's content parts, for appending one: the message must be a
 * user message, and string content becomes an array whose first text part is
 * the string (none when it is empty).
 */
static gw_status content_parts(gw_chat_request *request, yyjson_mut_val **parts) {
    yyjson_mut_val *message = yyjson_mut_arr_get_last(request->messages);
    const char *role = message ? yyjson_mut_get_str(yyjson_mut_obj_get(message, "role")) : NULL;
    if (!role || strcmp(role, "user")) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *content = yyjson_mut_obj_get(message, "content");
    if (!yyjson_mut_is_arr(content)) {
        yyjson_mut_val *text = NULL;
        if (yyjson_mut_is_str(content) && yyjson_mut_get_len(content) > 0) {
            text = yyjson_mut_obj(request->doc);
            if (!text || !yyjson_mut_obj_add_str(request->doc, text, "type", "text") ||
                !yyjson_mut_obj_add_strncpy(request->doc, text, "text", yyjson_mut_get_str(content),
                                            yyjson_mut_get_len(content))) {
                return GW_E_NOMEM;
            }
        }
        if (!yyjson_mut_set_arr(content) || (text && !yyjson_mut_arr_append(content, text))) {
            return GW_E_NOMEM;
        }
    }
    *parts = content;
    return GW_OK;
}

GW_API gw_status gw_chat_request_add_text_part(gw_chat_request *request, const char *text) {
    return gw_chat_request_add_text_part_n(request, text, text ? strlen(text) : 0);
}

GW_API gw_status gw_chat_request_add_text_part_n(gw_chat_request *request, const char *text, size_t length) {
    if (!request || !text) {
        return GW_E_CONFIG;
    }
    yyjson_mut_val *parts = NULL;
    gw_status status = content_parts(request, &parts);
    if (status != GW_OK) {
        return status;
    }
    yyjson_mut_val *part = yyjson_mut_obj(request->doc);
    if (!part || !yyjson_mut_obj_add_str(request->doc, part, "type", "text") ||
        !yyjson_mut_obj_add_strncpy(request->doc, part, "text", text, length) || !yyjson_mut_arr_append(parts, part)) {
        return GW_E_NOMEM;
    }
    return GW_OK;
}

static bool valid_detail(const char *detail) {
    return !detail || !strcmp(detail, "auto") || !strcmp(detail, "low") || !strcmp(detail, "high");
}

/* Appends an image part whose URL is `url`'s `length` bytes. */
static gw_status add_image_part(gw_chat_request *request, const char *url, size_t length, const char *detail) {
    yyjson_mut_val *parts = NULL;
    gw_status status = content_parts(request, &parts);
    if (status != GW_OK) {
        return status;
    }
    yyjson_mut_val *part = yyjson_mut_obj(request->doc);
    yyjson_mut_val *image = yyjson_mut_obj(request->doc);
    if (!part || !image || !yyjson_mut_obj_add_str(request->doc, part, "type", "image_url") ||
        !yyjson_mut_obj_add_strncpy(request->doc, image, "url", url, length) ||
        (detail && !yyjson_mut_obj_add_strcpy(request->doc, image, "detail", detail)) ||
        !yyjson_mut_obj_add_val(request->doc, part, "image_url", image) || !yyjson_mut_arr_append(parts, part)) {
        return GW_E_NOMEM;
    }
    return GW_OK;
}

GW_API gw_status gw_chat_request_add_image_url_part(gw_chat_request *request, const char *url, const char *detail) {
    if (!request || !url || !valid_detail(detail)) {
        return GW_E_CONFIG;
    }
    return add_image_part(request, url, strlen(url), detail);
}

GW_API gw_status gw_chat_request_add_image_part(gw_chat_request *request, const void *data, size_t length,
                                                const char *media_type, const char *detail) {
    static const char alphabet[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if (!request || (!data && length) || !media_type || !valid_detail(detail)) {
        return GW_E_CONFIG;
    }
    size_t type_length = strlen(media_type);
    size_t prefix = strlen("data:") + type_length + strlen(";base64,");
    if (length / 3 >= (SIZE_MAX - prefix) / 4 - 1) {
        return GW_E_CONFIG;
    }
    size_t size = prefix + (length + 2) / 3 * 4;
    char *url = gw_malloc(size + 1);
    if (!url) {
        return GW_E_NOMEM;
    }
    memcpy(url, "data:", 5);
    memcpy(url + 5, media_type, type_length);
    memcpy(url + 5 + type_length, ";base64,", 8);
    const unsigned char *bytes = data;
    char *out = url + prefix;
    for (size_t at = 0; at < length; at += 3) {
        size_t left = length - at;
        uint32_t n = ((uint32_t)bytes[at] << 16) | (left > 1 ? (uint32_t)bytes[at + 1] << 8 : 0) |
                     (left > 2 ? (uint32_t)bytes[at + 2] : 0);
        *out++ = alphabet[(n >> 18) & 63];
        *out++ = alphabet[(n >> 12) & 63];
        *out++ = left > 1 ? alphabet[(n >> 6) & 63] : '=';
        *out++ = left > 2 ? alphabet[n & 63] : '=';
    }
    *out = '\0';
    gw_status status = add_image_part(request, url, size, detail);
    gw_free(url);
    return status;
}

GW_API void gw_chat_request_free(gw_chat_request *request) {
    if (request) {
        yyjson_mut_doc_free(request->doc);
        gw_free(request);
    }
}

GW_API gw_embedding_request *gw_embedding_request_new(const char *model) {
    if (!model) {
        return NULL;
    }
    gw_embedding_request *request = gw_calloc(1, sizeof *request);
    if (request && !(request->doc = new_body(model, "input", &request->inputs))) {
        gw_free(request);
        return NULL;
    }
    return request;
}

GW_API gw_status gw_embedding_request_add_input(gw_embedding_request *request, const char *input) {
    return gw_embedding_request_add_input_n(request, input, input ? strlen(input) : 0);
}

GW_API gw_status gw_embedding_request_add_input_n(gw_embedding_request *request, const char *input, size_t length) {
    if (!request || !input) {
        return GW_E_CONFIG;
    }
    return yyjson_mut_arr_add_strncpy(request->doc, request->inputs, input, length) ? GW_OK : GW_E_NOMEM;
}

GW_API void gw_embedding_request_free(gw_embedding_request *request) {
    if (request) {
        yyjson_mut_doc_free(request->doc);
        gw_free(request);
    }
}

GW_API gw_image_request *gw_image_request_new(const char *model, const char *prompt) {
    if (!model || !prompt) {
        return NULL;
    }
    gw_image_request *request = gw_calloc(1, sizeof *request);
    if (!request) {
        return NULL;
    }
    request->doc = yyjson_mut_doc_new(gw_json_allocator());
    yyjson_mut_val *root = request->doc ? yyjson_mut_obj(request->doc) : NULL;
    if (!root || !yyjson_mut_obj_add_strcpy(request->doc, root, "model", model) ||
        !yyjson_mut_obj_add_strcpy(request->doc, root, "prompt", prompt)) {
        yyjson_mut_doc_free(request->doc);
        gw_free(request);
        return NULL;
    }
    yyjson_mut_doc_set_root(request->doc, root);
    return request;
}

/** Set (or replace) a member of an image request. */
static gw_status set_image_member(gw_image_request *request, const char *key, yyjson_mut_val *value) {
    yyjson_mut_val *root = yyjson_mut_doc_get_root(request->doc);
    yyjson_mut_obj_remove_key(root, key);
    return value && yyjson_mut_obj_add_val(request->doc, root, key, value) ? GW_OK : GW_E_NOMEM;
}

static gw_status set_image_string(gw_image_request *request, const char *key, const char *value) {
    if (!request || !value || !*value) {
        return GW_E_CONFIG;
    }
    return set_image_member(request, key, yyjson_mut_strcpy(request->doc, value));
}

GW_API gw_status gw_image_request_set_n(gw_image_request *request, int n) {
    if (!request || n < 1 || n > 4) {
        return GW_E_CONFIG;
    }
    return set_image_member(request, "n", yyjson_mut_sint(request->doc, n));
}

GW_API gw_status gw_image_request_set_size(gw_image_request *request, const char *size) {
    return set_image_string(request, "size", size);
}

GW_API gw_status gw_image_request_set_quality(gw_image_request *request, const char *quality) {
    return set_image_string(request, "quality", quality);
}

GW_API gw_status gw_image_request_set_output_format(gw_image_request *request, const char *output_format) {
    return set_image_string(request, "output_format", output_format);
}

GW_API gw_status gw_image_request_set_user(gw_image_request *request, const char *user) {
    return set_image_string(request, "user", user);
}

GW_API void gw_image_request_free(gw_image_request *request) {
    if (request) {
        yyjson_mut_doc_free(request->doc);
        gw_free(request);
    }
}

GW_API gw_status gw_chat_request_add_audio_part(gw_chat_request *request, const void *data, size_t length,
                                                const char *format) {
    static const char alphabet[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if (!request || (!data && length) || !format || !*format) {
        return GW_E_CONFIG;
    }
    if (length / 3 >= SIZE_MAX / 4 - 1) {
        return GW_E_CONFIG;
    }
    size_t size = (length + 2) / 3 * 4;
    char *encoded = gw_malloc(size + 1);
    if (!encoded) {
        return GW_E_NOMEM;
    }
    const unsigned char *bytes = data;
    char *out = encoded;
    for (size_t at = 0; at < length; at += 3) {
        size_t left = length - at;
        uint32_t n = ((uint32_t)bytes[at] << 16) | (left > 1 ? (uint32_t)bytes[at + 1] << 8 : 0) |
                     (left > 2 ? (uint32_t)bytes[at + 2] : 0);
        *out++ = alphabet[(n >> 18) & 63];
        *out++ = alphabet[(n >> 12) & 63];
        *out++ = left > 1 ? alphabet[(n >> 6) & 63] : '=';
        *out++ = left > 2 ? alphabet[n & 63] : '=';
    }
    *out = '\0';
    yyjson_mut_val *parts = NULL;
    gw_status status = content_parts(request, &parts);
    if (status == GW_OK) {
        yyjson_mut_val *part = yyjson_mut_obj(request->doc);
        yyjson_mut_val *audio = yyjson_mut_obj(request->doc);
        if (!part || !audio || !yyjson_mut_obj_add_str(request->doc, part, "type", "input_audio") ||
            !yyjson_mut_obj_add_strncpy(request->doc, audio, "data", encoded, size) ||
            !yyjson_mut_obj_add_strcpy(request->doc, audio, "format", format) ||
            !yyjson_mut_obj_add_val(request->doc, part, "input_audio", audio) || !yyjson_mut_arr_append(parts, part)) {
            status = GW_E_NOMEM;
        }
    }
    gw_free(encoded);
    return status;
}

/* ------------------------------------------------------------------ audio */

GW_API gw_transcription_request *gw_transcription_request_new(const char *model, const void *data, size_t length) {
    if (!model || (!data && length)) {
        return NULL;
    }
    gw_transcription_request *request = gw_calloc(1, sizeof *request);
    if (!request) {
        return NULL;
    }
    request->model = gw_strdup(model);
    request->filename = gw_strdup("audio");
    request->data = gw_malloc(length ? length : 1);
    if (!request->model || !request->filename || !request->data) {
        gw_transcription_request_free(request);
        return NULL;
    }
    if (length) {
        memcpy(request->data, data, length);
    }
    request->length = length;
    return request;
}

/** Replace one of a transcription request's text fields with a copy of `value`. */
static gw_status set_transcription_text(gw_transcription_request *request, char **field, const char *value) {
    if (!request || !value || !*value) {
        return GW_E_CONFIG;
    }
    char *copy = gw_strdup(value);
    if (!copy) {
        return GW_E_NOMEM;
    }
    gw_free(*field);
    *field = copy;
    return GW_OK;
}

GW_API gw_status gw_transcription_request_set_filename(gw_transcription_request *request, const char *filename) {
    return set_transcription_text(request, request ? &request->filename : NULL, filename);
}

GW_API gw_status gw_transcription_request_set_language(gw_transcription_request *request, const char *language) {
    return set_transcription_text(request, request ? &request->language : NULL, language);
}

GW_API gw_status gw_transcription_request_set_prompt(gw_transcription_request *request, const char *prompt) {
    return set_transcription_text(request, request ? &request->prompt : NULL, prompt);
}

GW_API gw_status gw_transcription_request_set_user(gw_transcription_request *request, const char *user) {
    return set_transcription_text(request, request ? &request->user : NULL, user);
}

GW_API gw_status gw_transcription_request_set_temperature(gw_transcription_request *request, double temperature) {
    if (!request || !(temperature >= 0.0 && temperature <= 1.0)) {
        return GW_E_CONFIG;
    }
    request->temperature = temperature;
    request->has_temperature = true;
    return GW_OK;
}

GW_API void gw_transcription_request_free(gw_transcription_request *request) {
    if (request) {
        gw_free(request->model);
        gw_free(request->data);
        gw_free(request->filename);
        gw_free(request->language);
        gw_free(request->prompt);
        gw_free(request->user);
        gw_free(request);
    }
}

GW_API gw_speech_request *gw_speech_request_new(const char *model, const char *input, const char *voice) {
    if (!model || !input || !voice) {
        return NULL;
    }
    gw_speech_request *request = gw_calloc(1, sizeof *request);
    if (!request) {
        return NULL;
    }
    request->doc = yyjson_mut_doc_new(gw_json_allocator());
    yyjson_mut_val *root = request->doc ? yyjson_mut_obj(request->doc) : NULL;
    if (!root || !yyjson_mut_obj_add_strcpy(request->doc, root, "model", model) ||
        !yyjson_mut_obj_add_strcpy(request->doc, root, "input", input) ||
        !yyjson_mut_obj_add_strcpy(request->doc, root, "voice", voice)) {
        yyjson_mut_doc_free(request->doc);
        gw_free(request);
        return NULL;
    }
    yyjson_mut_doc_set_root(request->doc, root);
    return request;
}

/** Set (or replace) a member of a speech request. */
static gw_status set_speech_member(gw_speech_request *request, const char *key, yyjson_mut_val *value) {
    yyjson_mut_val *root = yyjson_mut_doc_get_root(request->doc);
    yyjson_mut_obj_remove_key(root, key);
    return value && yyjson_mut_obj_add_val(request->doc, root, key, value) ? GW_OK : GW_E_NOMEM;
}

static gw_status set_speech_string(gw_speech_request *request, const char *key, const char *value) {
    if (!request || !value || !*value) {
        return GW_E_CONFIG;
    }
    return set_speech_member(request, key, yyjson_mut_strcpy(request->doc, value));
}

GW_API gw_status gw_speech_request_set_instructions(gw_speech_request *request, const char *instructions) {
    return set_speech_string(request, "instructions", instructions);
}

GW_API gw_status gw_speech_request_set_speed(gw_speech_request *request, double speed) {
    if (!request || !(speed >= 0.25 && speed <= 4.0)) {
        return GW_E_CONFIG;
    }
    return set_speech_member(request, "speed", yyjson_mut_real(request->doc, speed));
}

GW_API gw_status gw_speech_request_set_response_format(gw_speech_request *request, const char *response_format) {
    return set_speech_string(request, "response_format", response_format);
}

GW_API gw_status gw_speech_request_set_user(gw_speech_request *request, const char *user) {
    return set_speech_string(request, "user", user);
}

GW_API void gw_speech_request_free(gw_speech_request *request) {
    if (request) {
        yyjson_mut_doc_free(request->doc);
        gw_free(request);
    }
}
