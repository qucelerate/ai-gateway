// The playground's transcribe and speech modes (D-038): the aliases routed
// for transcription and for speech, the calls to the public audio APIs (with
// an ordinary `gw_` key, never the admin session) and the code that makes
// them.

import type { CatalogDeployment, CatalogPrice, CatalogRoute, ProviderFamily } from './api';
import { PYTHON_CLIENT_VERSION, RUST_CLIENT_VERSION, JAVA_CLIENT_VERSION, GO_MODULE_VERSION } from './client-versions';
import { InferenceError, type Usage } from './playground-api';
import {
  cString, goRawString, javaString, jsonString, rustString, shellQuoted, syntaxOf,
  type CodeStyle, type Language, type Snippet,
} from './playground-code';

export const TRANSCRIPTIONS_PATH = '/api/inference/v1/audio/transcriptions';
export const SPEECH_PATH = '/api/inference/v1/audio/speech';
/** Largest clip to transcribe: the gateway's `MAX_AUDIO_BYTES`. */
export const MAX_TRANSCRIPTION_BYTES = 25_000_000;
/** Longest transcription prompt, speech input and speech instructions, in characters. */
export const MAX_TRANSCRIPTION_PROMPT = 4096;
export const MAX_SPEECH_INPUT = 4096;
export const MAX_SPEECH_INSTRUCTIONS = 4096;
/** Longest voice name, in bytes; longest language code. */
const MAX_VOICE_BYTES = 64;
const MAX_LANGUAGE_BYTES = 16;

export type SpeechFormat = 'mp3' | 'opus' | 'aac' | 'flac' | 'wav' | 'pcm';
export const speechFormats: readonly SpeechFormat[] = ['mp3', 'opus', 'aac', 'flac', 'wav', 'pcm'];

/** An alias routed for transcription or speech, with its preferred
 * deployment's family and price. */
export type AudioModel = {
  alias: string;
  model: string;
  deploymentName: string;
  family: ProviderFamily;
  location: string | null;
  deployments: number;
  price: CatalogPrice | null;
};

/** The aliases of a release routed for `operation`, by alias. An alias
 * routed to several deployments (D-023) shows its preferred one: lowest
 * priority, then highest weight. */
export function audioModels(routes: CatalogRoute[], deployments: CatalogDeployment[], operation: 'transcription' | 'speech'): AudioModel[] {
  const byId = new Map(deployments.map(deployment => [deployment.id, deployment]));
  const models = new Map<string, AudioModel & { rank: [number, number]; ids: Set<string> }>();
  for (const route of routes) {
    if (route.operation !== operation) continue;
    const deployment = byId.get(route.deployment_id);
    const price = deployment?.operations.find(item => item.operation === operation)?.price ?? null;
    const rank: [number, number] = [route.priority ?? 1, -(route.weight ?? 1)];
    const existing = models.get(route.alias);
    const ids = existing?.ids ?? new Set<string>();
    ids.add(route.deployment_id);
    const better = !existing || rank[0] < existing.rank[0] || (rank[0] === existing.rank[0] && rank[1] < existing.rank[1]);
    if (existing && !better) {
      existing.deployments = ids.size;
      continue;
    }
    models.set(route.alias, {
      alias: route.alias,
      model: route.model,
      deploymentName: route.deployment_name,
      family: route.family,
      location: deployment?.location ?? null,
      deployments: ids.size,
      price,
      rank,
      ids,
    });
  }
  return [...models.values()]
    .map(({ rank: _rank, ids: _ids, ...model }) => model)
    .sort((a, b) => a.alias.localeCompare(b.alias));
}

/** A voice the family has, to start from. */
export const defaultVoice = (family: ProviderFamily | undefined) => (family === 'gemini' ? 'Kore' : family === 'bedrock' ? 'Joanna' : 'alloy');

// --------------------------------------------------------- transcription

/** The containers a transcription takes, by their bytes. */
export type TranscriptionFormat = 'wav' | 'mp3' | 'flac' | 'ogg' | 'mp4' | 'webm';

/** The format a clip's bytes are in, by signature, as the gateway reads
 * them; null for anything else. */
export function sniffTranscriptionFormat(bytes: Uint8Array): TranscriptionFormat | null {
  const ascii = (at: number, text: string) => bytes.length >= at + text.length && [...text].every((char, index) => bytes[at + index] === char.charCodeAt(0));
  if (ascii(0, 'RIFF') && ascii(8, 'WAVE')) return 'wav';
  if (ascii(0, 'fLaC')) return 'flac';
  if (ascii(0, 'OggS')) return 'ogg';
  if (ascii(4, 'ftyp')) return 'mp4';
  if (bytes.length >= 4 && bytes[0] === 0x1a && bytes[1] === 0x45 && bytes[2] === 0xdf && bytes[3] === 0xa3) return 'webm';
  if (ascii(0, 'ID3')) return 'mp3';
  if (bytes.length >= 2 && bytes[0] === 0xff && (bytes[1] & 0xe0) === 0xe0 && (bytes[1] & 0x06) !== 0) return 'mp3';
  return null;
}

/** The file name code reads a clip of `format` from. */
export const clipFileName = (format: TranscriptionFormat | null) => `clip.${format === 'mp4' ? 'm4a' : format ?? 'wav'}`;

/** What a transcription sends besides the clip: `fileName` is the file code
 * reads it from. Options are left out when blank. */
export type TranscriptionRequest = { model: string; fileName: string; language?: string; prompt?: string; temperature?: number };

/** The transcribe form as the pane holds it. */
export type TranscriptionForm = { alias: string; language: string; prompt: string; temperature: string };

/** The request the form makes for a clip of `format` (null while none is
 * chosen), or why it cannot be sent. */
export function transcriptionRequest(form: TranscriptionForm, clip: { format: TranscriptionFormat; bytes: number } | null): { request: TranscriptionRequest; error?: string } {
  const language = form.language.trim();
  const temperature = form.temperature.trim() ? Number(form.temperature) : undefined;
  const request: TranscriptionRequest = {
    model: form.alias,
    fileName: clipFileName(clip?.format ?? null),
    ...(language ? { language } : {}),
    ...(form.prompt ? { prompt: form.prompt } : {}),
    ...(temperature !== undefined && Number.isFinite(temperature) ? { temperature } : {}),
  };
  if (language && (language.length > MAX_LANGUAGE_BYTES || !/^[A-Za-z0-9-]+$/.test(language))) return { request, error: 'A language is a code such as en, or blank to detect it.' };
  if ([...form.prompt].length > MAX_TRANSCRIPTION_PROMPT) return { request, error: `A prompt is at most ${MAX_TRANSCRIPTION_PROMPT.toLocaleString('en')} characters.` };
  if (temperature !== undefined && !(Number.isFinite(temperature) && temperature >= 0 && temperature <= 1)) return { request, error: 'Temperature is a number from 0 to 1, or blank.' };
  if (!clip) return { request, error: 'Choose or record a clip to transcribe.' };
  return { request };
}

export type TranscriptionResult = { text: string; usage: Usage | null; requestId: string | null; totalMs: number };

/** A refused or failed inference response as an error. */
async function failure(response: Response, requestId: string | null): Promise<InferenceError> {
  let code = 'request_failed';
  let detail = `The gateway answered ${response.status}.`;
  let problemId: string | null = null;
  try {
    const problem = await response.json() as { code?: string; detail?: string; title?: string; request_id?: string };
    code = problem.code ?? code;
    detail = problem.detail || problem.title || detail;
    problemId = problem.request_id ?? null;
  } catch {
    // Not a problem document: keep the status.
  }
  return new InferenceError(response.status, code, detail, requestId ?? problemId);
}

/** Posts to the inference API with `apiKey` alone (D-007): never the
 * session, never cached. */
async function post(path: string, apiKey: string, body: BodyInit, headers: Record<string, string>, signal?: AbortSignal): Promise<Response> {
  try {
    return await fetch(path, {
      method: 'POST',
      credentials: 'omit',
      cache: 'no-store',
      headers: { Authorization: `Bearer ${apiKey}`, 'Idempotency-Key': crypto.randomUUID(), ...headers },
      body,
      signal,
    });
  } catch (caught) {
    if (caught instanceof DOMException && caught.name === 'AbortError') throw caught;
    throw new InferenceError(0, 'network_error', 'The gateway could not be reached.', null);
  }
}

/** Transcribes `clip` with `apiKey`, as a multipart form. */
export async function sendTranscription(
  apiKey: string,
  request: TranscriptionRequest,
  clip: Blob,
  { signal, now = () => performance.now() }: { signal?: AbortSignal; now?: () => number } = {},
): Promise<TranscriptionResult> {
  const started = now();
  const form = new FormData();
  form.append('file', clip, request.fileName);
  form.append('model', request.model);
  if (request.language !== undefined) form.append('language', request.language);
  if (request.prompt !== undefined) form.append('prompt', request.prompt);
  if (request.temperature !== undefined) form.append('temperature', String(request.temperature));
  form.append('response_format', 'json');
  // The browser sets the multipart Content-Type, with its boundary.
  const response = await post(TRANSCRIPTIONS_PATH, apiKey, form, { Accept: 'application/json' }, signal);
  const requestId = response.headers.get('X-Request-Id');
  if (!response.ok) throw await failure(response, requestId);
  const body = await response.json() as { text?: string; usage?: Usage };
  return { text: body.text ?? '', usage: body.usage ?? null, requestId, totalMs: now() - started };
}

// ---------------------------------------------------------------- speech

/** What a speech request sends: `response_format` is left out for MP3,
 * the default, and the options when blank. */
export type SpeechRequest = { model: string; input: string; voice: string; instructions?: string; speed?: number; response_format?: SpeechFormat };

/** The speech form as the pane holds it. */
export type SpeechForm = { alias: string; input: string; voice: string; instructions: string; speed: string; format: SpeechFormat };

/** The request the form makes, or why it cannot be sent. */
export function speechRequest(form: SpeechForm): { request: SpeechRequest; error?: string } {
  const speed = form.speed.trim() ? Number(form.speed) : undefined;
  const request: SpeechRequest = {
    model: form.alias,
    input: form.input,
    voice: form.voice.trim(),
    ...(form.instructions.trim() ? { instructions: form.instructions } : {}),
    ...(speed !== undefined && Number.isFinite(speed) ? { speed } : {}),
    ...(form.format !== 'mp3' ? { response_format: form.format } : {}),
  };
  if (!form.input.trim()) return { request, error: 'Write the text to speak.' };
  if ([...form.input].length > MAX_SPEECH_INPUT) return { request, error: `The text is at most ${MAX_SPEECH_INPUT.toLocaleString('en')} characters.` };
  const voiceBytes = new TextEncoder().encode(request.voice).length;
  if (voiceBytes === 0 || voiceBytes > MAX_VOICE_BYTES || /\p{Cc}/u.test(request.voice)) return { request, error: 'Name a voice of the model’s, such as alloy or Kore.' };
  if ([...form.instructions].length > MAX_SPEECH_INSTRUCTIONS) return { request, error: `Instructions are at most ${MAX_SPEECH_INSTRUCTIONS.toLocaleString('en')} characters.` };
  if (speed !== undefined && !(Number.isFinite(speed) && speed >= 0.25 && speed <= 4)) return { request, error: 'Speed is a number from 0.25 to 4, or blank.' };
  return { request };
}

/** The audio a speech request made, and its usage from the response's
 * `X-Gateway-Usage-*` headers (null when it sent none). */
export type SpeechResult = { audio: Blob; mediaType: string; bytes: number; usage: Usage | null; requestId: string | null; totalMs: number };

/** The usage a speech response's headers report, or null when they report
 * none. */
export function speechUsage(headers: Headers): Usage | null {
  const count = (name: string) => {
    const value = headers.get(`x-gateway-usage-${name}`);
    if (value === null || !/^\d+$/.test(value.trim())) return undefined;
    return Number(value);
  };
  const input = count('input-tokens');
  const output = count('output-tokens');
  const audioOutput = count('audio-output-tokens');
  const characters = count('characters');
  const quality = headers.get('x-gateway-usage-quality') ?? undefined;
  const completeness = headers.get('x-gateway-usage-completeness') ?? undefined;
  if ([input, output, audioOutput, characters].every(value => value === undefined)) return null;
  return {
    input_tokens: input ?? 0,
    output_tokens: output ?? 0,
    ...(audioOutput !== undefined ? { audio_output_tokens: audioOutput } : {}),
    ...(characters !== undefined ? { characters } : {}),
    ...(quality ? { quality } : {}),
    ...(completeness ? { completeness } : {}),
  };
}

const speechTypes: Record<SpeechFormat, string> = { mp3: 'audio/mpeg', opus: 'audio/ogg', aac: 'audio/aac', flac: 'audio/flac', wav: 'audio/wav', pcm: 'audio/pcm' };

/** Speaks `request` with `apiKey`. */
export async function sendSpeech(
  apiKey: string,
  request: SpeechRequest,
  { signal, now = () => performance.now() }: { signal?: AbortSignal; now?: () => number } = {},
): Promise<SpeechResult> {
  const started = now();
  const response = await post(SPEECH_PATH, apiKey, JSON.stringify(request), { 'Content-Type': 'application/json' }, signal);
  const requestId = response.headers.get('X-Request-Id');
  if (!response.ok) throw await failure(response, requestId);
  const mediaType = response.headers.get('Content-Type')?.split(';')[0].trim() || speechTypes[request.response_format ?? 'mp3'];
  const audio = await response.blob();
  return { audio, mediaType, bytes: audio.size, usage: speechUsage(response.headers), requestId, totalMs: now() - started };
}

/** The file name speech is saved under. */
export const speechFileName = (format: SpeechFormat) => `speech.${format}`;

// ----------------------------------------------------------------- code

/** Code for one language: `url` is the endpoint, `base` the gateway's
 * address a client is made with. */
type Generator<T> = (request: T, url: string, base: string) => { setup: string; code: string };

const REPO = 'https://github.com/qucelerate/ai-gateway';
const CPP_SETUP = `C++17. Build and install the C client from ${REPO} (clients/c: cmake -B build && cmake --build build && cmake --install build), then link qucelerate::ai-gateway or pkg-config qucelerate-ai-gateway.`;
/** A builder chain's lines, ended with a semicolon. */
const statement = (lines: string[]) => [...lines.slice(0, -1), `${lines.at(-1)};`];
/** A number as a floating-point literal. */
const float = (value: number) => (Number.isInteger(value) ? `${value}.0` : String(value));
/** The line that says where the clip is read from. */
const clipSetup = (request: TranscriptionRequest) => `Save the audio as ${request.fileName} in the folder you run it from.`;
/** The form fields a transcription sends besides the clip, in order. */
const textFields = (request: TranscriptionRequest): [string, string][] => [
  ['model', request.model],
  ...(request.language !== undefined ? [['language', request.language] as [string, string]] : []),
  ...(request.prompt !== undefined ? [['prompt', request.prompt] as [string, string]] : []),
  ...(request.temperature !== undefined ? [['temperature', String(request.temperature)] as [string, string]] : []),
];
/** The file speech is saved as. */
const speechFile = (request: SpeechRequest) => speechFileName(request.response_format ?? 'mp3');
/** The speech body as JSON, `indent` spaces deep, with U+2028 and U+2029
 * escaped for JavaScript. */
const speechBody = (request: SpeechRequest, indent?: number) =>
  JSON.stringify(request, null, indent).replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029');

/** Shared C++ lines: includes and the key check. */
const cppHead = (includes: string[]) => [
  '#include <gateway/gateway.hpp>',
  '',
  ...['<cstdlib>', '<iostream>', ...includes].sort().map(header => `#include ${header}`),
  '',
  'int main() {',
  '    const char *api_key = std::getenv("GATEWAY_API_KEY");',
  '    if (!api_key) {',
  '        std::cerr << "set GATEWAY_API_KEY\\n";',
  '        return 2;',
  '    }',
];
const cppTail = [
  '    } catch (const gateway::Error &error) {',
  '        std::cerr << error.what() << "\\n";',
  '        return 1;',
  '    }',
  '    return 0;',
  '}',
];

/** The Rust lines that make an idempotency key. */
const rustIdempotency = [
  '    // Any string unique to this call; retries of it reuse it.',
  '    // RandomState is seeded from the operating system per process.',
  '    let random = RandomState::new().build_hasher().finish();',
  '    let idempotency_key = format!("{:016x}{:x}", random, SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos());',
];
const rustRawSetup = '# Cargo.toml\n[dependencies]\nreqwest = { version = "0.12", default-features = false, features = ["blocking", "json", "rustls-tls"] }\nserde_json = "1"';
const rustClientSetup = `# Cargo.toml\n[dependencies]\nqucelerate-ai-gateway = "=${RUST_CLIENT_VERSION}"\ntokio = { version = "1", features = ["macros", "rt-multi-thread"] }`;
const goClientSetup = `go get github.com/qucelerate/ai-gateway/clients/go@${GO_MODULE_VERSION}  # Go 1.22+`;
const javaClientSetup = `Java 17+. Depend on com.qucelerate:qucelerate-ai-gateway:${JAVA_CLIENT_VERSION} (Maven Central).`;

/** Go lines that make a random idempotency key and send `req`. */
const goSend = [
  '\tkey := make([]byte, 16)',
  '\tif _, err := rand.Read(key); err != nil {',
  '\t\tlog.Fatal(err)',
  '\t}',
  '\treq.Header.Set("Authorization", "Bearer "+os.Getenv("GATEWAY_API_KEY"))',
  '\treq.Header.Set("Idempotency-Key", hex.EncodeToString(key))',
  '\tresp, err := http.DefaultClient.Do(req)',
  '\tif err != nil {',
  '\t\tlog.Fatal(err)',
  '\t}',
  '\tdefer resp.Body.Close()',
  '\tif resp.StatusCode != http.StatusOK {',
  '\t\tproblem, _ := io.ReadAll(resp.Body)',
  '\t\tlog.Fatalf("%s: %s", resp.Status, problem)',
  '\t}',
];
const goCheck = ['\tif err != nil {', '\t\tlog.Fatal(err)', '\t}'];

/** C lines that make the Authorization and Idempotency-Key headers. */
const cHeaders = [
  '    char authorization[512];',
  '    snprintf(authorization, sizeof authorization, "Authorization: Bearer %s", api_key);',
  '    /* Any string unique to this call; retries of it reuse it. */',
  '    /* 16 random bytes from the operating system (POSIX). */',
  '    unsigned char random[16];',
  '    FILE *urandom = fopen("/dev/urandom", "rb");',
  '    if (!urandom || fread(random, 1, sizeof random, urandom) != sizeof random) {',
  '        fputs("cannot read /dev/urandom\\n", stderr);',
  '        return 2;',
  '    }',
  '    fclose(urandom);',
  '    char idempotency[64] = "Idempotency-Key: ";',
  '    size_t used = strlen(idempotency);',
  '    for (size_t i = 0; i < sizeof random; i++) {',
  '        snprintf(idempotency + used + 2 * i, sizeof idempotency - used - 2 * i, "%02x", random[i]);',
  '    }',
];
const cKeyCheck = [
  '    const char *api_key = getenv("GATEWAY_API_KEY");',
  '    if (!api_key) {',
  '        fputs("set GATEWAY_API_KEY\\n", stderr);',
  '        return 2;',
  '    }',
];

// Transcription ---------------------------------------------------------

const transcriptionClients: Partial<Record<Language, Generator<TranscriptionRequest>>> = {
  python: (request, _url, base) => ({
    setup: `pip install qucelerate-ai-gateway==${PYTHON_CLIENT_VERSION}  # Python 3.10+. ${clipSetup(request)}`,
    code: [
      'import os',
      '',
      'from qucelerate_ai_gateway import Client',
      '',
      `with Client(${jsonString(base)}, os.environ["GATEWAY_API_KEY"]) as client:`,
      '    response = client.audio_transcriptions(',
      `        ${jsonString(request.model)},`,
      `        ${jsonString(request.fileName)},`,
      ...(request.language !== undefined ? [`        language=${jsonString(request.language)},`] : []),
      ...(request.prompt !== undefined ? [`        prompt=${jsonString(request.prompt)},`] : []),
      ...(request.temperature !== undefined ? [`        temperature=${float(request.temperature)},`] : []),
      '    )',
      'print(response.text)',
      'print("usage:", response.usage)',
    ].join('\n'),
  }),
  rust: (request, _url, base) => ({
    setup: `${rustClientSetup}\n# ${clipSetup(request)}`,
    code: [
      'use qucelerate_ai_gateway::{Client, TranscriptionRequest};',
      '',
      '#[tokio::main]',
      'async fn main() -> Result<(), Box<dyn std::error::Error>> {',
      `    let client = Client::builder(${rustString(base)})`,
      '        .api_key(std::env::var("GATEWAY_API_KEY")?)',
      '        .build()?;',
      ...statement([
        `    let request = TranscriptionRequest::new(${rustString(request.model)}, std::fs::read(${rustString(request.fileName)})?, ${rustString(request.fileName)})`,
        ...(request.language !== undefined ? [`        .language(${rustString(request.language)})`] : []),
        ...(request.prompt !== undefined ? [`        .prompt(${rustString(request.prompt)})`] : []),
        ...(request.temperature !== undefined ? [`        .temperature(${float(request.temperature)})`] : []),
      ]),
      '    let response = client.audio_transcriptions(&request).await?;',
      '    println!("{}", response.text);',
      '    println!("usage: {:?}", response.usage);',
      '    Ok(())',
      '}',
    ].join('\n'),
  }),
  go: (request, _url, base) => ({
    setup: `${goClientSetup}. ${clipSetup(request)}`,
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
      `\tclip, err := os.ReadFile(${jsonString(request.fileName)})`,
      ...goCheck,
      '\tresponse, err := client.AudioTranscriptions(context.Background(), gateway.TranscriptionRequest{',
      `\t\tModel:    ${jsonString(request.model)},`,
      '\t\tFile:     clip,',
      `\t\tFileName: ${jsonString(request.fileName)},`,
      ...(request.language !== undefined ? [`\t\tLanguage: ${jsonString(request.language)},`] : []),
      ...(request.prompt !== undefined ? [`\t\tPrompt: ${jsonString(request.prompt)},`] : []),
      ...(request.temperature !== undefined ? [`\t\tTemperature: gateway.Float(${float(request.temperature)}),`] : []),
      '\t})',
      ...goCheck,
      '\tfmt.Println(response.Text)',
      '\tif response.Usage != nil {',
      '\t\tfmt.Printf("usage: %+v\\n", *response.Usage)',
      '\t}',
      '}',
    ].join('\n'),
  }),
  java: (request, _url, base) => ({
    setup: `${javaClientSetup} ${clipSetup(request)}`,
    code: [
      'import com.qucelerate.aigateway.GatewayClient;',
      'import com.qucelerate.aigateway.TranscriptionRequest;',
      'import com.qucelerate.aigateway.TranscriptionResponse;',
      'import java.nio.file.Files;',
      'import java.nio.file.Path;',
      '',
      'public class Transcribe {',
      '    public static void main(String[] args) throws Exception {',
      `        GatewayClient client = GatewayClient.builder(${javaString(base)})`,
      '                .apiKey(System.getenv("GATEWAY_API_KEY"))',
      '                .build();',
      ...statement([
        `        TranscriptionRequest request = new TranscriptionRequest(${javaString(request.model)}, Files.readAllBytes(Path.of(${javaString(request.fileName)})), ${javaString(request.fileName)})`,
        ...(request.language !== undefined ? [`                .withLanguage(${javaString(request.language)})`] : []),
        ...(request.prompt !== undefined ? [`                .withPrompt(${javaString(request.prompt)})`] : []),
        ...(request.temperature !== undefined ? [`                .withTemperature(${float(request.temperature)})`] : []),
      ]),
      '        TranscriptionResponse response = client.audioTranscriptions(request);',
      '        System.out.println(response.text());',
      '        System.out.println("usage: " + response.usage());',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, _url, base) => ({
    setup: `${CPP_SETUP} ${clipSetup(request)}`,
    code: [
      ...cppHead(['<fstream>', '<iterator>']),
      `    std::ifstream clip(${cString(request.fileName)}, std::ios::binary);`,
      '    if (!clip) {',
      `        std::cerr << ${cString(`cannot read ${request.fileName}\n`)};`,
      '        return 2;',
      '    }',
      '    try {',
      `        gateway::Client client({${cString(base)}, api_key});`,
      '        gateway::TranscriptionRequest request;',
      `        request.model = ${cString(request.model)};`,
      '        request.file.assign(std::istreambuf_iterator<char>(clip), std::istreambuf_iterator<char>());',
      `        request.filename = ${cString(request.fileName)};`,
      ...(request.language !== undefined ? [`        request.language = ${cString(request.language)};`] : []),
      ...(request.prompt !== undefined ? [`        request.prompt = ${cString(request.prompt)};`] : []),
      ...(request.temperature !== undefined ? [`        request.temperature = ${float(request.temperature)};`] : []),
      '        auto response = client.audio_transcriptions(request);',
      '        std::cout << response.text << "\\n";',
      ...cppTail,
    ].join('\n'),
  }),
};

const transcriptionRaw: Record<Language, Generator<TranscriptionRequest>> = {
  curl: (request, url) => ({
    setup: `Needs curl and uuidgen. Set GATEWAY_API_KEY to an API key with the Inference scope. ${clipSetup(request)}`,
    code: [
      `curl ${shellQuoted(url)} \\`,
      '  -H "Authorization: Bearer $GATEWAY_API_KEY" \\',
      '  -H "Idempotency-Key: $(uuidgen)" \\',
      `  -F file=@${request.fileName} \\`,
      ...textFields(request).map(([name, value], index, all) => `  --form-string ${shellQuoted(`${name}=${value}`)}${index < all.length - 1 ? ' \\' : ''}`),
    ].join('\n'),
  }),
  python: (request, url) => ({
    setup: `Standard library only (Python 3.8+). ${clipSetup(request)}`,
    code: [
      'import json',
      'import os',
      'import urllib.request',
      'import uuid',
      'from pathlib import Path',
      '',
      `fields = {${textFields(request).map(([name, value]) => `${jsonString(name)}: ${jsonString(value)}`).join(', ')}}`,
      '# A multipart form: each field, then the clip.',
      'boundary = uuid.uuid4().hex',
      'body = b""',
      'for name, value in fields.items():',
      '    body += f\'--{boundary}\\r\\nContent-Disposition: form-data; name="{name}"\\r\\n\\r\\n{value}\\r\\n\'.encode()',
      `body += f'--{boundary}\\r\\nContent-Disposition: form-data; name="file"; filename="${request.fileName}"\\r\\nContent-Type: application/octet-stream\\r\\n\\r\\n'.encode()`,
      `body += Path(${jsonString(request.fileName)}).read_bytes() + f"\\r\\n--{boundary}--\\r\\n".encode()`,
      'request = urllib.request.Request(',
      `    ${jsonString(url)},`,
      '    data=body,',
      '    headers={',
      '        "Authorization": "Bearer " + os.environ["GATEWAY_API_KEY"],',
      '        "Content-Type": "multipart/form-data; boundary=" + boundary,',
      '        "Idempotency-Key": str(uuid.uuid4()),',
      '    },',
      ')',
      'with urllib.request.urlopen(request) as response:',
      '    answer = json.load(response)',
      'print(answer["text"])',
      'print("usage:", answer.get("usage"))',
    ].join('\n'),
  }),
  javascript: (request, url) => ({
    setup: `Node.js 18 or later, no dependencies: save as transcribe.mjs and run GATEWAY_API_KEY=… node transcribe.mjs. ${clipSetup(request)}`,
    code: [
      'import { readFile } from "node:fs/promises";',
      '',
      'const form = new FormData();',
      `form.append("file", new Blob([await readFile(${jsonString(request.fileName)})]), ${jsonString(request.fileName)});`,
      ...textFields(request).map(([name, value]) => `form.append(${jsonString(name)}, ${jsonString(value)});`),
      `const response = await fetch(${jsonString(url)}, {`,
      '  method: "POST",',
      '  headers: {',
      '    Authorization: `Bearer ${process.env.GATEWAY_API_KEY}`,',
      '    "Idempotency-Key": crypto.randomUUID(),',
      '  },',
      '  body: form,',
      '});',
      'if (!response.ok) throw new Error(`${response.status}: ${await response.text()}`);',
      'const answer = await response.json();',
      'console.log(answer.text);',
      'console.log("usage:", answer.usage);',
    ].join('\n'),
  }),
  rust: (request, url) => ({
    setup: `${rustRawSetup}\n# ${clipSetup(request)}`,
    code: [
      'use std::collections::hash_map::RandomState;',
      'use std::hash::{BuildHasher, Hasher};',
      'use std::time::{SystemTime, UNIX_EPOCH};',
      '',
      'fn main() -> Result<(), Box<dyn std::error::Error>> {',
      ...rustIdempotency,
      '    // A multipart form: each field, then the clip.',
      '    let boundary = format!("gateway-{random:016x}");',
      '    let mut body = Vec::new();',
      `    for (name, value) in [${textFields(request).map(([name, value]) => `(${rustString(name)}, ${rustString(value)})`).join(', ')}] {`,
      '        body.extend_from_slice(format!("--{boundary}\\r\\nContent-Disposition: form-data; name=\\"{name}\\"\\r\\n\\r\\n{value}\\r\\n").as_bytes());',
      '    }',
      `    body.extend_from_slice(format!("--{boundary}\\r\\nContent-Disposition: form-data; name=\\"file\\"; filename=\\"{}\\"\\r\\nContent-Type: application/octet-stream\\r\\n\\r\\n", ${rustString(request.fileName)}).as_bytes());`,
      `    body.extend_from_slice(&std::fs::read(${rustString(request.fileName)})?);`,
      '    body.extend_from_slice(format!("\\r\\n--{boundary}--\\r\\n").as_bytes());',
      '    let response = reqwest::blocking::Client::new()',
      `        .post(${rustString(url)})`,
      '        .bearer_auth(std::env::var("GATEWAY_API_KEY")?)',
      '        .header("Idempotency-Key", idempotency_key)',
      '        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))',
      '        .body(body)',
      '        .send()?',
      '        .error_for_status()?;',
      '    let answer: serde_json::Value = response.json()?;',
      '    println!("{}", answer["text"].as_str().unwrap_or_default());',
      '    println!("usage: {}", answer["usage"]);',
      '    Ok(())',
      '}',
    ].join('\n'),
  }),
  go: (request, url) => ({
    setup: `Standard library only (Go 1.20+). ${clipSetup(request)}`,
    code: [
      'package main',
      '',
      'import (',
      '\t"bytes"',
      '\t"crypto/rand"',
      '\t"encoding/hex"',
      '\t"encoding/json"',
      '\t"fmt"',
      '\t"io"',
      '\t"log"',
      '\t"mime/multipart"',
      '\t"net/http"',
      '\t"os"',
      ')',
      '',
      'func main() {',
      '\t// A multipart form: each field, then the clip.',
      '\tvar body bytes.Buffer',
      '\tform := multipart.NewWriter(&body)',
      `\tfor _, field := range [][2]string{${textFields(request).map(([name, value]) => `{${jsonString(name)}, ${goRawString(value)}}`).join(', ')}} {`,
      '\t\tif err := form.WriteField(field[0], field[1]); err != nil {',
      '\t\t\tlog.Fatal(err)',
      '\t\t}',
      '\t}',
      `\tclip, err := os.ReadFile(${jsonString(request.fileName)})`,
      ...goCheck,
      `\tpart, err := form.CreateFormFile("file", ${jsonString(request.fileName)})`,
      ...goCheck,
      '\tif _, err := part.Write(clip); err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      '\tif err := form.Close(); err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      `\treq, err := http.NewRequest("POST", ${jsonString(url)}, &body)`,
      ...goCheck,
      '\treq.Header.Set("Content-Type", form.FormDataContentType())',
      ...goSend,
      '\tvar answer struct {',
      '\t\tText  string         `json:"text"`',
      '\t\tUsage map[string]any `json:"usage"`',
      '\t}',
      '\tif err := json.NewDecoder(resp.Body).Decode(&answer); err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      '\tfmt.Println(answer.Text)',
      '\tfmt.Println("usage:", answer.Usage)',
      '}',
    ].join('\n'),
  }),
  java: (request, url) => ({
    setup: `JDK 17+ only (java.net.http). Parse the JSON with the library you use; this prints it. ${clipSetup(request)}`,
    code: [
      'import java.io.ByteArrayOutputStream;',
      'import java.net.URI;',
      'import java.net.http.HttpClient;',
      'import java.net.http.HttpRequest;',
      'import java.net.http.HttpResponse;',
      'import java.nio.charset.StandardCharsets;',
      'import java.nio.file.Files;',
      'import java.nio.file.Path;',
      'import java.util.UUID;',
      '',
      'public class Transcribe {',
      '    public static void main(String[] args) throws Exception {',
      '        // A multipart form: each field, then the clip.',
      '        String boundary = UUID.randomUUID().toString();',
      '        ByteArrayOutputStream body = new ByteArrayOutputStream();',
      `        String[][] fields = {${textFields(request).map(([name, value]) => `{${javaString(name)}, ${javaString(value)}}`).join(', ')}};`,
      '        for (String[] field : fields) {',
      '            body.write(("--" + boundary + "\\r\\nContent-Disposition: form-data; name=\\"" + field[0] + "\\"\\r\\n\\r\\n" + field[1] + "\\r\\n").getBytes(StandardCharsets.UTF_8));',
      '        }',
      `        body.write(("--" + boundary + "\\r\\nContent-Disposition: form-data; name=\\"file\\"; filename=\\"" + ${javaString(request.fileName)} + "\\"\\r\\nContent-Type: application/octet-stream\\r\\n\\r\\n").getBytes(StandardCharsets.UTF_8));`,
      `        body.write(Files.readAllBytes(Path.of(${javaString(request.fileName)})));`,
      '        body.write(("\\r\\n--" + boundary + "--\\r\\n").getBytes(StandardCharsets.UTF_8));',
      '        HttpRequest request = HttpRequest.newBuilder()',
      `                .uri(URI.create(${javaString(url)}))`,
      '                .header("Authorization", "Bearer " + System.getenv("GATEWAY_API_KEY"))',
      '                .header("Content-Type", "multipart/form-data; boundary=" + boundary)',
      '                .header("Idempotency-Key", UUID.randomUUID().toString())',
      '                .POST(HttpRequest.BodyPublishers.ofByteArray(body.toByteArray()))',
      '                .build();',
      '        HttpResponse<String> response = HttpClient.newHttpClient().send(request, HttpResponse.BodyHandlers.ofString());',
      '        System.out.println(response.statusCode() + " " + response.body());',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, url) => ({
    setup: `C with libcurl: cc transcribe.c $(pkg-config --cflags --libs libcurl). It prints the response; parse the JSON with the library you use. ${clipSetup(request)}`,
    code: [
      '#include <curl/curl.h>',
      '#include <stdio.h>',
      '#include <stdlib.h>',
      '#include <string.h>',
      '',
      'int main(void) {',
      ...cKeyCheck,
      ...cHeaders,
      '',
      '    curl_global_init(CURL_GLOBAL_DEFAULT);',
      '    CURL *curl = curl_easy_init();',
      '    /* A multipart form: the clip, then each field. */',
      '    curl_mime *form = curl_mime_init(curl);',
      '    curl_mimepart *part = curl_mime_addpart(form);',
      '    curl_mime_name(part, "file");',
      `    curl_mime_filedata(part, ${cString(request.fileName)});`,
      ...textFields(request).flatMap(([name, value]) => [
        '    part = curl_mime_addpart(form);',
        `    curl_mime_name(part, ${cString(name)});`,
        `    curl_mime_data(part, ${cString(value)}, CURL_ZERO_TERMINATED);`,
      ]),
      '    struct curl_slist *headers = NULL;',
      '    headers = curl_slist_append(headers, authorization);',
      '    headers = curl_slist_append(headers, idempotency);',
      `    curl_easy_setopt(curl, CURLOPT_URL, ${cString(url)});`,
      '    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);',
      '    curl_easy_setopt(curl, CURLOPT_MIMEPOST, form);',
      '    curl_easy_setopt(curl, CURLOPT_FAILONERROR, 1L);',
      '    CURLcode result = curl_easy_perform(curl);',
      '    if (result != CURLE_OK) {',
      '        fprintf(stderr, "%s\\n", curl_easy_strerror(result));',
      '    }',
      '    curl_mime_free(form);',
      '    curl_slist_free_all(headers);',
      '    curl_easy_cleanup(curl);',
      '    curl_global_cleanup();',
      '    return result == CURLE_OK ? 0 : 1;',
      '}',
    ].join('\n'),
  }),
};

// Speech ----------------------------------------------------------------

const rustFormats: Record<SpeechFormat, string> = { mp3: 'Mp3', opus: 'Opus', aac: 'Aac', flac: 'Flac', wav: 'Wav', pcm: 'Pcm' };

const speechClients: Partial<Record<Language, Generator<SpeechRequest>>> = {
  python: (request, _url, base) => ({
    setup: `pip install qucelerate-ai-gateway==${PYTHON_CLIENT_VERSION}  # Python 3.10+`,
    code: [
      'import os',
      '',
      'from qucelerate_ai_gateway import Client',
      '',
      `with Client(${jsonString(base)}, os.environ["GATEWAY_API_KEY"]) as client:`,
      '    response = client.audio_speech(',
      `        ${jsonString(request.model)},`,
      `        ${jsonString(request.input)},`,
      `        ${jsonString(request.voice)},`,
      ...(request.instructions !== undefined ? [`        instructions=${jsonString(request.instructions)},`] : []),
      ...(request.speed !== undefined ? [`        speed=${float(request.speed)},`] : []),
      ...(request.response_format !== undefined ? [`        response_format=${jsonString(request.response_format)},`] : []),
      '    )',
      `with open(${jsonString(speechFile(request))}, "wb") as file:`,
      '    file.write(response.audio)',
      'print("usage:", response.usage)',
    ].join('\n'),
  }),
  rust: (request, _url, base) => ({
    setup: rustClientSetup,
    code: [
      `use qucelerate_ai_gateway::{Client, ${request.response_format !== undefined ? 'SpeechFormat, ' : ''}SpeechRequest};`,
      '',
      '#[tokio::main]',
      'async fn main() -> Result<(), Box<dyn std::error::Error>> {',
      `    let client = Client::builder(${rustString(base)})`,
      '        .api_key(std::env::var("GATEWAY_API_KEY")?)',
      '        .build()?;',
      ...statement([
        `    let request = SpeechRequest::new(${rustString(request.model)}, ${rustString(request.input)}, ${rustString(request.voice)})`,
        ...(request.instructions !== undefined ? [`        .instructions(${rustString(request.instructions)})`] : []),
        ...(request.speed !== undefined ? [`        .speed(${float(request.speed)})`] : []),
        ...(request.response_format !== undefined ? [`        .response_format(SpeechFormat::${rustFormats[request.response_format]})`] : []),
      ]),
      '    let response = client.audio_speech(&request).await?;',
      `    std::fs::write(${rustString(speechFile(request))}, &response.audio)?;`,
      '    println!("usage: {:?}", response.usage);',
      '    Ok(())',
      '}',
    ].join('\n'),
  }),
  go: (request, _url, base) => ({
    setup: goClientSetup,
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
      '\tresponse, err := client.AudioSpeech(context.Background(), gateway.SpeechRequest{',
      `\t\tModel: ${jsonString(request.model)},`,
      `\t\tInput: ${jsonString(request.input)},`,
      `\t\tVoice: ${jsonString(request.voice)},`,
      ...(request.instructions !== undefined ? [`\t\tInstructions: ${jsonString(request.instructions)},`] : []),
      ...(request.speed !== undefined ? [`\t\tSpeed: gateway.Float(${float(request.speed)}),`] : []),
      ...(request.response_format !== undefined ? [`\t\tResponseFormat: gateway.SpeechFormat${request.response_format === 'opus' ? 'Opus' : request.response_format.toUpperCase()},`] : []),
      '\t})',
      ...goCheck,
      `\tif err := os.WriteFile(${jsonString(speechFile(request))}, response.Audio, 0o644); err != nil {`,
      '\t\tlog.Fatal(err)',
      '\t}',
      '\tif response.Usage != nil {',
      '\t\tfmt.Printf("usage: %+v\\n", *response.Usage)',
      '\t}',
      '}',
    ].join('\n'),
  }),
  java: (request, _url, base) => ({
    setup: javaClientSetup,
    code: [
      'import com.qucelerate.aigateway.GatewayClient;',
      'import com.qucelerate.aigateway.SpeechRequest;',
      'import com.qucelerate.aigateway.SpeechResponse;',
      'import java.nio.file.Files;',
      'import java.nio.file.Path;',
      '',
      'public class Speech {',
      '    public static void main(String[] args) throws Exception {',
      `        GatewayClient client = GatewayClient.builder(${javaString(base)})`,
      '                .apiKey(System.getenv("GATEWAY_API_KEY"))',
      '                .build();',
      ...statement([
        `        SpeechRequest request = new SpeechRequest(${javaString(request.model)}, ${javaString(request.input)}, ${javaString(request.voice)})`,
        ...(request.instructions !== undefined ? [`                .withInstructions(${javaString(request.instructions)})`] : []),
        ...(request.speed !== undefined ? [`                .withSpeed(${float(request.speed)})`] : []),
        ...(request.response_format !== undefined ? [`                .withResponseFormat(${javaString(request.response_format)})`] : []),
      ]),
      '        SpeechResponse response = client.audioSpeech(request);',
      `        Files.write(Path.of(${javaString(speechFile(request))}), response.audio());`,
      '        System.out.println("usage: " + response.usage());',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, _url, base) => ({
    setup: CPP_SETUP,
    code: [
      ...cppHead(['<fstream>']),
      '    try {',
      `        gateway::Client client({${cString(base)}, api_key});`,
      '        gateway::SpeechRequest request;',
      `        request.model = ${cString(request.model)};`,
      `        request.input = ${cString(request.input)};`,
      `        request.voice = ${cString(request.voice)};`,
      ...(request.instructions !== undefined ? [`        request.instructions = ${cString(request.instructions)};`] : []),
      ...(request.speed !== undefined ? [`        request.speed = ${float(request.speed)};`] : []),
      ...(request.response_format !== undefined ? [`        request.response_format = ${cString(request.response_format)};`] : []),
      '        auto response = client.audio_speech(request);',
      `        std::ofstream file(${cString(speechFile(request))}, std::ios::binary);`,
      '        file << response.audio;',
      ...cppTail,
    ].join('\n'),
  }),
};

const speechRaw: Record<Language, Generator<SpeechRequest>> = {
  curl: (request, url) => ({
    setup: 'Needs curl 7.76+ and uuidgen. Set GATEWAY_API_KEY to an API key with the Inference scope. The usage is in the X-Gateway-Usage-* response headers.',
    code: [
      `curl ${shellQuoted(url)} \\`,
      '  -H "Authorization: Bearer $GATEWAY_API_KEY" \\',
      '  -H "Content-Type: application/json" \\',
      '  -H "Idempotency-Key: $(uuidgen)" \\',
      `  -d ${shellQuoted(speechBody(request, 2))} \\`,
      '  --fail-with-body \\',
      '  --dump-header headers.txt \\',
      `  --output ${speechFile(request)}`,
      "grep -i '^x-gateway-usage-' headers.txt",
    ].join('\n'),
  }),
  python: (request, url) => ({
    setup: 'Standard library only (Python 3.8+).',
    code: [
      'import json',
      'import os',
      'import urllib.request',
      'import uuid',
      'from pathlib import Path',
      '',
      `body = ${speechBody(request, 4)}`,
      'request = urllib.request.Request(',
      `    ${jsonString(url)},`,
      '    data=json.dumps(body).encode(),',
      '    headers={',
      '        "Authorization": "Bearer " + os.environ["GATEWAY_API_KEY"],',
      '        "Content-Type": "application/json",',
      '        "Idempotency-Key": str(uuid.uuid4()),',
      '    },',
      ')',
      'with urllib.request.urlopen(request) as response:',
      `    Path(${jsonString(speechFile(request))}).write_bytes(response.read())`,
      '    # The usage is in the response headers.',
      '    for name, value in response.headers.items():',
      '        if name.lower().startswith("x-gateway-usage-"):',
      '            print(name, value)',
    ].join('\n'),
  }),
  javascript: (request, url) => ({
    setup: 'Node.js 18 or later, no dependencies: save as speech.mjs and run GATEWAY_API_KEY=… node speech.mjs.',
    code: [
      'import { writeFile } from "node:fs/promises";',
      '',
      `const response = await fetch(${jsonString(url)}, {`,
      '  method: "POST",',
      '  headers: {',
      '    Authorization: `Bearer ${process.env.GATEWAY_API_KEY}`,',
      '    "Content-Type": "application/json",',
      '    "Idempotency-Key": crypto.randomUUID(),',
      '  },',
      `  body: JSON.stringify(${speechBody(request, 2).replace(/\n/g, '\n  ')}),`,
      '});',
      'if (!response.ok) throw new Error(`${response.status}: ${await response.text()}`);',
      `await writeFile(${jsonString(speechFile(request))}, Buffer.from(await response.arrayBuffer()));`,
      '// The usage is in the response headers.',
      'for (const [name, value] of response.headers) {',
      '  if (name.startsWith("x-gateway-usage-")) console.log(name, value);',
      '}',
    ].join('\n'),
  }),
  rust: (request, url) => ({
    setup: rustRawSetup,
    code: [
      'use std::collections::hash_map::RandomState;',
      'use std::hash::{BuildHasher, Hasher};',
      'use std::time::{SystemTime, UNIX_EPOCH};',
      '',
      'fn main() -> Result<(), Box<dyn std::error::Error>> {',
      ...rustIdempotency,
      `    let body: serde_json::Value = serde_json::from_str(${rustString(speechBody(request))})?;`,
      '    let response = reqwest::blocking::Client::new()',
      `        .post(${rustString(url)})`,
      '        .bearer_auth(std::env::var("GATEWAY_API_KEY")?)',
      '        .header("Idempotency-Key", idempotency_key)',
      '        .json(&body)',
      '        .send()?',
      '        .error_for_status()?;',
      '    // The usage is in the response headers.',
      '    for (name, value) in response.headers() {',
      '        if name.as_str().starts_with("x-gateway-usage-") {',
      '            println!("{}: {}", name, value.to_str().unwrap_or_default());',
      '        }',
      '    }',
      `    std::fs::write(${rustString(speechFile(request))}, response.bytes()?)?;`,
      '    Ok(())',
      '}',
    ].join('\n'),
  }),
  go: (request, url) => ({
    setup: 'Standard library only (Go 1.20+).',
    code: [
      'package main',
      '',
      'import (',
      '\t"bytes"',
      '\t"crypto/rand"',
      '\t"encoding/hex"',
      '\t"fmt"',
      '\t"io"',
      '\t"log"',
      '\t"net/http"',
      '\t"os"',
      '\t"strings"',
      ')',
      '',
      'func main() {',
      `\tbody := []byte(${goRawString(speechBody(request, 2))})`,
      `\treq, err := http.NewRequest("POST", ${jsonString(url)}, bytes.NewReader(body))`,
      ...goCheck,
      '\treq.Header.Set("Content-Type", "application/json")',
      ...goSend,
      `\tout, err := os.Create(${jsonString(speechFile(request))})`,
      ...goCheck,
      '\tdefer out.Close()',
      '\tif _, err := io.Copy(out, resp.Body); err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      '\t// The usage is in the response headers.',
      '\tfor name, values := range resp.Header {',
      '\t\tif strings.HasPrefix(strings.ToLower(name), "x-gateway-usage-") {',
      '\t\t\tfmt.Println(name, values[0])',
      '\t\t}',
      '\t}',
      '}',
    ].join('\n'),
  }),
  java: (request, url) => ({
    setup: 'JDK 17+ only (java.net.http).',
    code: [
      'import java.net.URI;',
      'import java.net.http.HttpClient;',
      'import java.net.http.HttpRequest;',
      'import java.net.http.HttpResponse;',
      'import java.nio.file.Path;',
      'import java.util.UUID;',
      '',
      'public class Speech {',
      '    public static void main(String[] args) throws Exception {',
      `        String body = ${javaString(speechBody(request))};`,
      '        HttpRequest request = HttpRequest.newBuilder()',
      `                .uri(URI.create(${javaString(url)}))`,
      '                .header("Authorization", "Bearer " + System.getenv("GATEWAY_API_KEY"))',
      '                .header("Content-Type", "application/json")',
      '                .header("Idempotency-Key", UUID.randomUUID().toString())',
      '                .POST(HttpRequest.BodyPublishers.ofString(body))',
      '                .build();',
      `        HttpResponse<Path> response = HttpClient.newHttpClient().send(request, HttpResponse.BodyHandlers.ofFile(Path.of(${javaString(speechFile(request))})));`,
      '        System.out.println(response.statusCode() + " " + response.body());',
      '        // The usage is in the response headers.',
      '        response.headers().map().forEach((name, values) -> {',
      '            if (name.toLowerCase().startsWith("x-gateway-usage-")) System.out.println(name + ": " + values.get(0));',
      '        });',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, url) => ({
    setup: 'C with libcurl: cc speech.c $(pkg-config --cflags --libs libcurl). It prints the usage headers.',
    code: [
      '#include <ctype.h>',
      '#include <curl/curl.h>',
      '#include <stdio.h>',
      '#include <stdlib.h>',
      '#include <string.h>',
      '',
      '/* Prints the X-Gateway-Usage-* response headers: the usage. */',
      'static size_t print_usage(char *line, size_t size, size_t count, void *unused) {',
      '    (void)unused;',
      '    static const char prefix[] = "x-gateway-usage-";',
      '    size_t length = size * count, i = 0;',
      '    while (i < sizeof prefix - 1 && i < length && tolower((unsigned char)line[i]) == prefix[i]) i++;',
      '    if (i == sizeof prefix - 1) fwrite(line, 1, length, stdout);',
      '    return length;',
      '}',
      '',
      'int main(void) {',
      ...cKeyCheck,
      `    const char *body = ${cString(speechBody(request))};`,
      ...cHeaders,
      `    FILE *out = fopen(${cString(speechFile(request))}, "wb");`,
      '    if (!out) {',
      `        fputs(${cString(`cannot write ${speechFile(request)}\n`)}, stderr);`,
      '        return 2;',
      '    }',
      '',
      '    curl_global_init(CURL_GLOBAL_DEFAULT);',
      '    CURL *curl = curl_easy_init();',
      '    struct curl_slist *headers = NULL;',
      '    headers = curl_slist_append(headers, authorization);',
      '    headers = curl_slist_append(headers, "Content-Type: application/json");',
      '    headers = curl_slist_append(headers, idempotency);',
      `    curl_easy_setopt(curl, CURLOPT_URL, ${cString(url)});`,
      '    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);',
      '    curl_easy_setopt(curl, CURLOPT_POSTFIELDS, body);',
      '    curl_easy_setopt(curl, CURLOPT_WRITEDATA, out);',
      '    curl_easy_setopt(curl, CURLOPT_HEADERFUNCTION, print_usage);',
      '    curl_easy_setopt(curl, CURLOPT_FAILONERROR, 1L);',
      '    CURLcode result = curl_easy_perform(curl);',
      '    if (result != CURLE_OK) {',
      '        fprintf(stderr, "%s\\n", curl_easy_strerror(result));',
      '    }',
      '    curl_slist_free_all(headers);',
      '    curl_easy_cleanup(curl);',
      '    curl_global_cleanup();',
      '    fclose(out);',
      '    return result == CURLE_OK ? 0 : 1;',
      '}',
    ].join('\n'),
  }),
};

/** Whether a client library transcribes and speaks in `language`: every
 * language but curl and JavaScript, which have no client. */
export const hasAudioClient = (language: Language) => transcriptionClients[language] !== undefined;

/** The snippet a generator makes, shown in `style` where a client exists. */
function make<T>(clients: Partial<Record<Language, Generator<T>>>, raw: Record<Language, Generator<T>>, path: string, language: Language, style: CodeStyle, request: T, baseUrl: string): Snippet {
  const base = baseUrl.replace(/\/+$/, '');
  const client = style === 'client' ? clients[language] : undefined;
  const { setup, code } = (client ?? raw[language])(request, `${base}${path}`, base);
  const note = style === 'client' && !client
    ? language === 'javascript'
      ? 'There is no JavaScript client yet, so this is raw fetch for Node.js 18 or later.'
      : 'curl is raw HTTP; choose another language for a client.'
    : undefined;
  return { language, style: client ? 'client' : 'raw', syntax: syntaxOf[language], setup, code, ...(note ? { note } : {}) };
}

/** Code that transcribes the clip `request` names. */
export function transcriptionSnippet(language: Language, style: CodeStyle, request: TranscriptionRequest, baseUrl: string): Snippet {
  return make(transcriptionClients, transcriptionRaw, TRANSCRIPTIONS_PATH, language, style, request, baseUrl);
}

/** Code that speaks `request` and saves the audio as speech.mp3 (or the
 * format asked for). */
export function speechSnippet(language: Language, style: CodeStyle, request: SpeechRequest, baseUrl: string): Snippet {
  const shown = request.input.trim() ? request : { ...request, input: 'Hello from the gateway.' };
  return make(speechClients, speechRaw, SPEECH_PATH, language, style, { ...shown, voice: shown.voice || 'alloy' }, baseUrl);
}
