// *Continue in code* for voice mode (D-039): code that mints a client
// secret for a browser, in every language, with the gateway's client where
// it has one; and a minimal session, in browser JavaScript with the secret
// and in Python (`websockets`) with the key.

import { PYTHON_CLIENT_VERSION, RUST_CLIENT_VERSION, JAVA_CLIENT_VERSION, GO_MODULE_VERSION } from './client-versions';
import {
  cString, goRawString, javaString, jsonString, rustString, shellQuoted, syntaxOf,
  type CodeStyle, type Language, type Snippet,
} from './playground-code';
import { CLIENT_SECRETS_PATH, REALTIME_PATH, SECRET_SECONDS, type ClientSecretRequest } from './playground-realtime';

/** Code for one language: `url` is the endpoint, `base` the gateway's
 * address a client is made with. */
type Generator = (request: ClientSecretRequest, url: string, base: string) => { setup: string; code: string };

const REPO = 'https://github.com/qucelerate/ai-gateway';
const CPP_SETUP = `C++17. Build and install the C client from ${REPO} (clients/c: cmake -B build && cmake --build build && cmake --install build), then link qucelerate::ai-gateway or pkg-config qucelerate-ai-gateway.`;
const KEY_NOTE = 'Run it on your server, never in the browser: it holds the key.';
const rustClientSetup = `# Cargo.toml\n[dependencies]\nqucelerate-ai-gateway = "=${RUST_CLIENT_VERSION}"\ntokio = { version = "1", features = ["macros", "rt-multi-thread"] }`;
const rustRawSetup = '# Cargo.toml\n[dependencies]\nreqwest = { version = "0.12", default-features = false, features = ["blocking", "json", "rustls-tls"] }\nserde_json = "1"';
const goClientSetup = `go get github.com/qucelerate/ai-gateway/clients/go@${GO_MODULE_VERSION}  # Go 1.22+`;
const javaClientSetup = `Java 17+. Depend on com.qucelerate:qucelerate-ai-gateway:${JAVA_CLIENT_VERSION} (Maven Central).`;

/** The request body as JSON, `indent` spaces deep, with U+2028 and U+2029
 * escaped for JavaScript. */
const body = (request: ClientSecretRequest, indent?: number) =>
  JSON.stringify(request, null, indent).replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029');
const seconds = (request: ClientSecretRequest) => request.expires_in ?? SECRET_SECONDS;

const goCheck = ['\tif err != nil {', '\t\tlog.Fatal(err)', '\t}'];

// Gateway clients ---------------------------------------------------------

const clients: Partial<Record<Language, Generator>> = {
  python: (request, _url, base) => ({
    setup: `pip install qucelerate-ai-gateway==${PYTHON_CLIENT_VERSION}  # Python 3.10+. ${KEY_NOTE}`,
    code: [
      'import os',
      '',
      'from qucelerate_ai_gateway import Client',
      '',
      `with Client(${jsonString(base)}, os.environ["GATEWAY_API_KEY"]) as client:`,
      `    secret = client.realtime_client_secret(${jsonString(request.model)}, expires_in=${seconds(request)})`,
      '# Hand secret.value to the page; it opens one session before secret.expires_at.',
      'print(secret.value, secret.expires_at)',
    ].join('\n'),
  }),
  rust: (request, _url, base) => ({
    setup: `${rustClientSetup}\n# ${KEY_NOTE}`,
    code: [
      'use qucelerate_ai_gateway::Client;',
      '',
      '#[tokio::main]',
      'async fn main() -> Result<(), Box<dyn std::error::Error>> {',
      `    let client = Client::builder(${rustString(base)})`,
      '        .api_key(std::env::var("GATEWAY_API_KEY")?)',
      '        .build()?;',
      '    let secret = client',
      `        .realtime_client_secret(${rustString(request.model)}, Some(${seconds(request)}), None)`,
      '        .await?;',
      '    // Hand secret.value to the page; it opens one session before secret.expires_at.',
      '    println!("{} {}", secret.value, secret.expires_at);',
      '    Ok(())',
      '}',
    ].join('\n'),
  }),
  go: (request, _url, base) => ({
    setup: `${goClientSetup}. ${KEY_NOTE}`,
    code: [
      'package main',
      '',
      'import (',
      '\t"context"',
      '\t"fmt"',
      '\t"log"',
      '\t"os"',
      '',
      '\tgateway "github.com/qucelerate/ai-gateway/clients/go"',
      ')',
      '',
      'func main() {',
      `\tclient, err := gateway.NewClient(${jsonString(base)}, os.Getenv("GATEWAY_API_KEY"))`,
      ...goCheck,
      '\tsecret, err := client.RealtimeClientSecret(context.Background(), gateway.RealtimeClientSecretRequest{',
      `\t\tModel:     ${jsonString(request.model)},`,
      `\t\tExpiresIn: ${seconds(request)},`,
      '\t})',
      ...goCheck,
      '\t// Hand secret.Value to the page; it opens one session before secret.ExpiresAt.',
      '\tfmt.Println(secret.Value, secret.ExpiresAt)',
      '}',
    ].join('\n'),
  }),
  java: (request, _url, base) => ({
    setup: `${javaClientSetup} ${KEY_NOTE}`,
    code: [
      'import com.qucelerate.aigateway.GatewayClient;',
      'import com.qucelerate.aigateway.RealtimeClientSecret;',
      'import com.qucelerate.aigateway.RealtimeClientSecretRequest;',
      '',
      'public class ClientSecret {',
      '    public static void main(String[] args) throws Exception {',
      `        GatewayClient client = GatewayClient.builder(${javaString(base)})`,
      '                .apiKey(System.getenv("GATEWAY_API_KEY"))',
      '                .build();',
      `        RealtimeClientSecret secret = client.realtimeClientSecret(new RealtimeClientSecretRequest(${javaString(request.model)}).withExpiresIn(${seconds(request)}));`,
      '        // Hand secret.value() to the page; it opens one session before secret.expiresAt().',
      '        System.out.println(secret.value() + " " + secret.expiresAt());',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, _url, base) => ({
    setup: `${CPP_SETUP} ${KEY_NOTE}`,
    code: [
      '#include <gateway/gateway.hpp>',
      '',
      '#include <cstdlib>',
      '#include <iostream>',
      '',
      'int main() {',
      '    const char *api_key = std::getenv("GATEWAY_API_KEY");',
      '    if (!api_key) {',
      '        std::cerr << "set GATEWAY_API_KEY\\n";',
      '        return 2;',
      '    }',
      '    try {',
      `        gateway::Client client({${cString(base)}, api_key});`,
      `        gateway::RealtimeSecret secret = client.realtime_client_secret(${cString(request.model)}, ${seconds(request)});`,
      '        // Hand secret.value to the page; it opens one session before secret.expires_at.',
      '        std::cout << secret.value << " " << secret.expires_at << "\\n";',
      '    } catch (const gateway::Error &error) {',
      '        std::cerr << error.what() << "\\n";',
      '        return 1;',
      '    }',
      '    return 0;',
      '}',
    ].join('\n'),
  }),
};

// Raw HTTP ----------------------------------------------------------------

const raw: Record<Language, Generator> = {
  curl: (request, url) => ({
    setup: `Needs curl. Set GATEWAY_API_KEY to an API key with the Inference scope. ${KEY_NOTE}`,
    code: [
      `curl ${shellQuoted(url)} \\`,
      '  -H "Authorization: Bearer $GATEWAY_API_KEY" \\',
      '  -H "Content-Type: application/json" \\',
      `  -d ${shellQuoted(body(request))}`,
    ].join('\n'),
  }),
  python: (request, url) => ({
    setup: `Standard library only (Python 3.8+). ${KEY_NOTE}`,
    code: [
      'import json',
      'import os',
      'import urllib.request',
      '',
      `body = ${body(request, 4)}`,
      'request = urllib.request.Request(',
      `    ${jsonString(url)},`,
      '    data=json.dumps(body).encode(),',
      '    headers={',
      '        "Authorization": "Bearer " + os.environ["GATEWAY_API_KEY"],',
      '        "Content-Type": "application/json",',
      '    },',
      ')',
      'with urllib.request.urlopen(request) as response:',
      '    secret = json.load(response)',
      '# Hand secret["value"] to the page; it opens one session before secret["expires_at"].',
      'print(secret["value"], secret["expires_at"])',
    ].join('\n'),
  }),
  javascript: (request, url) => ({
    setup: `Node.js 18 or later, no dependencies: save as secret.mjs and run GATEWAY_API_KEY=… node secret.mjs. ${KEY_NOTE}`,
    code: [
      `const response = await fetch(${jsonString(url)}, {`,
      '  method: "POST",',
      '  headers: {',
      '    Authorization: `Bearer ${process.env.GATEWAY_API_KEY}`,',
      '    "Content-Type": "application/json",',
      '  },',
      `  body: JSON.stringify(${body(request, 2).replace(/\n/g, '\n  ')}),`,
      '});',
      'if (!response.ok) throw new Error(`${response.status}: ${await response.text()}`);',
      'const secret = await response.json();',
      '// Hand secret.value to the page; it opens one session before secret.expires_at.',
      'console.log(secret.value, secret.expires_at);',
    ].join('\n'),
  }),
  rust: (request, url) => ({
    setup: `${rustRawSetup}\n# ${KEY_NOTE}`,
    code: [
      'fn main() -> Result<(), Box<dyn std::error::Error>> {',
      `    let body: serde_json::Value = serde_json::from_str(${rustString(body(request))})?;`,
      '    let secret: serde_json::Value = reqwest::blocking::Client::new()',
      `        .post(${rustString(url)})`,
      '        .bearer_auth(std::env::var("GATEWAY_API_KEY")?)',
      '        .json(&body)',
      '        .send()?',
      '        .error_for_status()?',
      '        .json()?;',
      '    // Hand secret["value"] to the page; it opens one session before secret["expires_at"].',
      '    println!("{} {}", secret["value"].as_str().unwrap_or_default(), secret["expires_at"]);',
      '    Ok(())',
      '}',
    ].join('\n'),
  }),
  go: (request, url) => ({
    setup: `Standard library only (Go 1.20+). ${KEY_NOTE}`,
    code: [
      'package main',
      '',
      'import (',
      '\t"bytes"',
      '\t"encoding/json"',
      '\t"fmt"',
      '\t"io"',
      '\t"log"',
      '\t"net/http"',
      '\t"os"',
      ')',
      '',
      'func main() {',
      `\tbody := []byte(${goRawString(body(request))})`,
      `\treq, err := http.NewRequest("POST", ${jsonString(url)}, bytes.NewReader(body))`,
      ...goCheck,
      '\treq.Header.Set("Authorization", "Bearer "+os.Getenv("GATEWAY_API_KEY"))',
      '\treq.Header.Set("Content-Type", "application/json")',
      '\tresp, err := http.DefaultClient.Do(req)',
      ...goCheck,
      '\tdefer resp.Body.Close()',
      '\tif resp.StatusCode != http.StatusOK {',
      '\t\tproblem, _ := io.ReadAll(resp.Body)',
      '\t\tlog.Fatalf("%s: %s", resp.Status, problem)',
      '\t}',
      '\tvar secret struct {',
      '\t\tValue     string `json:"value"`',
      '\t\tExpiresAt int64  `json:"expires_at"`',
      '\t}',
      '\tif err := json.NewDecoder(resp.Body).Decode(&secret); err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      '\t// Hand secret.Value to the page; it opens one session before secret.ExpiresAt.',
      '\tfmt.Println(secret.Value, secret.ExpiresAt)',
      '}',
    ].join('\n'),
  }),
  java: (request, url) => ({
    setup: `JDK 17+ only (java.net.http). Parse the JSON with the library you use; this prints it. ${KEY_NOTE}`,
    code: [
      'import java.net.URI;',
      'import java.net.http.HttpClient;',
      'import java.net.http.HttpRequest;',
      'import java.net.http.HttpResponse;',
      '',
      'public class ClientSecret {',
      '    public static void main(String[] args) throws Exception {',
      `        String body = ${javaString(body(request))};`,
      '        HttpRequest request = HttpRequest.newBuilder()',
      `                .uri(URI.create(${javaString(url)}))`,
      '                .header("Authorization", "Bearer " + System.getenv("GATEWAY_API_KEY"))',
      '                .header("Content-Type", "application/json")',
      '                .POST(HttpRequest.BodyPublishers.ofString(body))',
      '                .build();',
      '        HttpResponse<String> response = HttpClient.newHttpClient().send(request, HttpResponse.BodyHandlers.ofString());',
      '        // {"value": …, "expires_at": …, "model": …}: hand value to the page.',
      '        System.out.println(response.statusCode() + " " + response.body());',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, url) => ({
    setup: `C with libcurl: cc secret.c $(pkg-config --cflags --libs libcurl). It prints the JSON; parse it with the library you use. ${KEY_NOTE}`,
    code: [
      '#include <curl/curl.h>',
      '#include <stdio.h>',
      '#include <stdlib.h>',
      '',
      'int main(void) {',
      '    const char *api_key = getenv("GATEWAY_API_KEY");',
      '    if (!api_key) {',
      '        fputs("set GATEWAY_API_KEY\\n", stderr);',
      '        return 2;',
      '    }',
      `    const char *body = ${cString(body(request))};`,
      '    char authorization[512];',
      '    snprintf(authorization, sizeof authorization, "Authorization: Bearer %s", api_key);',
      '',
      '    curl_global_init(CURL_GLOBAL_DEFAULT);',
      '    CURL *curl = curl_easy_init();',
      '    struct curl_slist *headers = NULL;',
      '    headers = curl_slist_append(headers, authorization);',
      '    headers = curl_slist_append(headers, "Content-Type: application/json");',
      `    curl_easy_setopt(curl, CURLOPT_URL, ${cString(url)});`,
      '    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);',
      '    curl_easy_setopt(curl, CURLOPT_POSTFIELDS, body);',
      '    curl_easy_setopt(curl, CURLOPT_FAILONERROR, 1L);',
      '    /* {"value": …, "expires_at": …, "model": …}: hand value to the page. */',
      '    CURLcode result = curl_easy_perform(curl);',
      '    if (result != CURLE_OK) {',
      '        fprintf(stderr, "%s\\n", curl_easy_strerror(result));',
      '    }',
      '    curl_slist_free_all(headers);',
      '    curl_easy_cleanup(curl);',
      '    curl_global_cleanup();',
      '    return result == CURLE_OK ? 0 : 1;',
      '}',
    ].join('\n'),
  }),
};

/** Whether the gateway's client mints client secrets in `language`. */
export const hasRealtimeClient = (language: Language) => clients[language] !== undefined;

/** Code that mints a client secret for a session on `request.model`. */
export function clientSecretSnippet(language: Language, style: CodeStyle, request: ClientSecretRequest, baseUrl: string): Snippet {
  const base = baseUrl.replace(/\/+$/, '');
  const client = style === 'client' ? clients[language] : undefined;
  const { setup, code } = (client ?? raw[language])(request, `${base}${CLIENT_SECRETS_PATH}`, base);
  const note = style === 'client' && !client
    ? language === 'javascript'
      ? 'There is no JavaScript client yet, so this is raw fetch for Node.js 18 or later.'
      : 'curl is raw HTTP; choose another language for a client.'
    : undefined;
  return { language, style: client ? 'client' : 'raw', syntax: syntaxOf[language], setup, code, ...(note ? { note } : {}) };
}

// The session -------------------------------------------------------------

/** The two ways a session is opened in code: a browser page with a secret,
 * or a server with the key. */
export type ConnectKind = 'browser' | 'python';
export const connectKinds: readonly (readonly [ConnectKind, string])[] = [
  ['browser', 'Browser JavaScript, with the secret'],
  ['python', 'Python (websockets), with the key'],
];

/** The address of a session on `model`. */
const socketUrl = (base: string, model: string) => `${base.replace(/^http/, 'ws')}${REALTIME_PATH}?model=${encodeURIComponent(model)}`;

/** A minimal session on `model` with `voice`: it says one thing and prints
 * what the model says back, and the response's usage. */
export function connectSnippet(kind: ConnectKind, model: string, voice: string, baseUrl: string): Snippet {
  const base = baseUrl.replace(/\/+$/, '');
  const url = socketUrl(base, model);
  const update = { type: 'session.update', session: { type: 'realtime', audio: { input: { turn_detection: { type: 'server_vad' } }, output: { voice } } } };
  const say = { type: 'conversation.item.create', item: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'Say hello in one sentence.' }] } };
  const json = (value: unknown) => JSON.stringify(value).replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029');
  if (kind === 'browser') {
    return {
      language: 'javascript',
      style: 'raw',
      syntax: syntaxOf.javascript,
      setup: `A page's script (an ES module). Your server mints the secret (the code above) and hands the page its value; the page never holds the key. Send microphone audio as input_audio_buffer.append events (base64 PCM16 at 24 kHz) and play response.output_audio.delta the same way.`,
      code: [
        '// Your server mints the secret for this page (the code above).',
        'const { value: secret } = await (await fetch("/realtime-secret", { method: "POST" })).json();',
        `const socket = new WebSocket(${jsonString(url)}, ["realtime", \`gateway-client-secret.\${secret}\`]);`,
        'socket.addEventListener("open", () => {',
        `  socket.send(JSON.stringify(${json(update)}));`,
        `  socket.send(JSON.stringify(${json(say)}));`,
        '  socket.send(JSON.stringify({ type: "response.create" }));',
        '});',
        'socket.addEventListener("message", ({ data }) => {',
        '  const event = JSON.parse(data);',
        '  if (event.type === "response.output_audio_transcript.delta") console.log(event.delta);',
        '  if (event.type === "response.done") console.log("usage:", event.response.usage);',
        '  if (event.type === "error") console.error(event.error.code, event.error.message);',
        '});',
        '// 1008 is a budget or limit, its reason the problem code; 1011 a provider failure.',
        'socket.addEventListener("close", ({ code, reason }) => console.log("closed", code, reason));',
      ].join('\n'),
    };
  }
  return {
    language: 'python',
    style: 'raw',
    syntax: syntaxOf.python,
    setup: 'pip install "websockets>=14"  # Python 3.9+. On a server: it holds the key.',
    code: [
      'import asyncio',
      'import json',
      'import os',
      '',
      'import websockets',
      '',
      '',
      'async def main():',
      '    async with websockets.connect(',
      `        ${jsonString(url)},`,
      '        additional_headers={"Authorization": "Bearer " + os.environ["GATEWAY_API_KEY"]},',
      '    ) as socket:',
      `        await socket.send(json.dumps(${json(update)}))`,
      `        await socket.send(json.dumps(${json(say)}))`,
      '        await socket.send(json.dumps({"type": "response.create"}))',
      '        async for message in socket:',
      '            event = json.loads(message)',
      '            if event["type"] == "response.output_audio_transcript.delta":',
      '                print(event["delta"], end="", flush=True)',
      '            elif event["type"] == "error":',
      '                print("\\nerror:", event["error"]["code"], event["error"]["message"])',
      '            elif event["type"] == "response.done":',
      '                print("\\nusage:", event["response"]["usage"])',
      '                break',
      '',
      '',
      'asyncio.run(main())',
    ].join('\n'),
  };
}
