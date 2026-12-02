/// <reference types="node" />
// Compiles the playground's snippets with real toolchains, for a prompt that
// holds everything a string literal must escape. Slow and dependent on what
// is installed, so it runs only when asked:
//
//   PLAYGROUND_CHECK_SNIPPETS=1 npx vitest run src/playground-snippets.check.test.ts
//
// Each check is skipped when its tool is missing. Rust needs the crates in
// Cargo's cache (it builds offline); Go and the Java client (which needs
// Jackson) are checked only where `go` and `mvn` exist.

import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { speechSnippet, transcriptionSnippet, type SpeechRequest, type TranscriptionRequest } from './playground-audio-modes';
import { requestBody, snippet, type ChatAudio, type ChatImage, type CodeStyle, type Language, type PlaygroundRequest } from './playground-code';
import { imageGenerationSnippet, type ImageGenerationRequest } from './playground-image-generation';
import { clientSecretSnippet, connectSnippet, type ConnectKind } from './playground-realtime-code';
import type { ClientSecretRequest } from './playground-realtime';

const enabled = Boolean(process.env.PLAYGROUND_CHECK_SNIPPETS);
const repo = resolve(__dirname, '../../..');
const hostile = 'Quote " and \' and ` and \\ and \\u0041 and $HOME ${x} %s ??= ???- \nnext\r\ttab \u0001\u0007\u007f   \u{1F600} é';
const request: PlaygroundRequest = {
  model: 'chat-"default"',
  messages: [{ role: 'system', content: 'Be brief.' }, { role: 'user', content: hostile }, { role: 'assistant', content: 'ok' }, { role: 'developer', content: 'x' }],
  max_tokens: 64,
  temperature: 1,
};
// A conversation with tools: a call, its result, and every option set.
const toolRequest: PlaygroundRequest = {
  model: 'chat-default',
  messages: [
    { role: 'user', content: hostile },
    { role: 'assistant', content: '', tool_calls: [{ id: 'call_"1"', type: 'function', function: { name: 'get_weather', arguments: '{"city":"Par\\"is"}' } }] },
    { role: 'tool', content: hostile, tool_call_id: 'call_"1"' },
  ],
  tools: [
    { type: 'function', function: { name: 'get_weather', description: hostile, parameters: { type: 'object', properties: { city: { type: 'string', description: hostile } }, required: ['city'], additionalProperties: false } } },
    { type: 'function', function: { name: 'now' } },
  ],
  tool_choice: { type: 'function', function: { name: 'get_weather' } },
  parallel_tool_calls: false,
};
// Images (D-036): two in one message, one alone in another; the code reads
// them from photo-1.png, photo-2.jpg and photo-3.png.
const pngBytes = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64');
const jpegBytes = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0xff, 0xd9]);
const png: ChatImage = { name: 'dot.png', mediaType: 'image/png', bytes: pngBytes.length, dataUrl: `data:image/png;base64,${pngBytes.toString('base64')}` };
const jpeg: ChatImage = { name: 'x.jpg', mediaType: 'image/jpeg', bytes: jpegBytes.length, dataUrl: `data:image/jpeg;base64,${jpegBytes.toString('base64')}` };
const imageRequest: PlaygroundRequest = {
  model: 'vision-"default"',
  messages: [
    { role: 'user', content: hostile, images: [png, jpeg] },
    { role: 'assistant', content: 'ok' },
    { role: 'user', content: '', images: [{ ...png }] },
  ],
  max_tokens: 64,
};
// Audio (D-038): a WAV and an MP3 in one message, a WAV alone in another;
// the code reads them from clip-1.wav, clip-2.mp3 and clip-3.wav.
const wavBytes = Buffer.from('UklGRiwAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQgAAAAAAAAAAAAAAA==', 'base64');
const mp3Bytes = Buffer.from([0x49, 0x44, 0x33, 4, 0, 0, 0, 0, 0, 0, 0xff, 0xfb, 0x90, 0x64]);
const wav: ChatAudio = { name: 'a.wav', format: 'wav', mediaType: 'audio/wav', bytes: wavBytes.length, dataUrl: `data:audio/wav;base64,${wavBytes.toString('base64')}` };
const mp3: ChatAudio = { name: 'b.mp3', format: 'mp3', mediaType: 'audio/mpeg', bytes: mp3Bytes.length, dataUrl: `data:audio/mpeg;base64,${mp3Bytes.toString('base64')}` };
const audioRequest: PlaygroundRequest = {
  model: 'ears-"default"',
  messages: [
    { role: 'user', content: hostile, audio: [wav, mp3] },
    { role: 'assistant', content: 'ok' },
    { role: 'user', content: '', audio: [{ ...wav }] },
  ],
  max_tokens: 64,
};
const base = 'https://gateway.example.com';
const variants = (language: Language, style: CodeStyle) => [request, toolRequest, imageRequest, audioRequest].flatMap((shown, at) => [false, true].map(stream => ({
  name: `${language}_${style}_${stream ? 'stream' : 'unary'}${['', '_tools', '_images', '_audio'][at]}`,
  stream,
  code: snippet(language, style, shown, { baseUrl: base, stream }).code,
})));

function has(tool: string): boolean {
  return spawnSync('sh', ['-c', `command -v ${tool}`]).status === 0;
}

function run(command: string, args: string[], cwd?: string) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8', timeout: 600_000 });
  if (result.status !== 0) throw new Error(`${command} ${args.join(' ')}\n${result.stdout}\n${result.stderr}`);
}

const dir = enabled ? mkdtempSync(join(tmpdir(), 'playground-snippets-')) : '';
/** The image and audio files the snippets read, in `folder`. */
function writeImages(folder: string) {
  writeFileSync(join(folder, 'photo-1.png'), pngBytes);
  writeFileSync(join(folder, 'photo-2.jpg'), jpegBytes);
  writeFileSync(join(folder, 'photo-3.png'), pngBytes);
  writeFileSync(join(folder, 'clip.wav'), wavBytes);
  writeFileSync(join(folder, 'clip-1.wav'), wavBytes);
  writeFileSync(join(folder, 'clip-2.mp3'), mp3Bytes);
  writeFileSync(join(folder, 'clip-3.wav'), wavBytes);
}

/** The include folder for libcurl: a stand-in for its header where it is
 * not installed. */
function curlHeaders(): string {
  const include = join(dir, 'include');
  if (spawnSync('sh', ['-c', 'echo "#include <curl/curl.h>" | gcc -fsyntax-only -x c -']).status !== 0) {
    mkdirSync(join(include, 'curl'), { recursive: true });
    writeFileSync(join(include, 'curl', 'curl.h'), [
      '#include <stddef.h>',
      'typedef void CURL; typedef int CURLcode; typedef int CURLoption;',
      'struct curl_slist;',
      'enum { CURLE_OK = 0, CURL_GLOBAL_DEFAULT = 3, CURLOPT_URL = 1, CURLOPT_HTTPHEADER, CURLOPT_POSTFIELDS, CURLOPT_WRITEFUNCTION, CURLOPT_WRITEDATA, CURLOPT_FAILONERROR, CURLOPT_MIMEPOST, CURLOPT_HEADERFUNCTION };',
      'typedef struct curl_mime curl_mime; typedef struct curl_mimepart curl_mimepart;',
      '#define CURL_ZERO_TERMINATED ((size_t)-1)',
      'curl_mime *curl_mime_init(CURL *); curl_mimepart *curl_mime_addpart(curl_mime *); void curl_mime_free(curl_mime *);',
      'CURLcode curl_mime_name(curl_mimepart *, const char *); CURLcode curl_mime_filedata(curl_mimepart *, const char *); CURLcode curl_mime_data(curl_mimepart *, const char *, size_t);',
      'CURLcode curl_global_init(long); void curl_global_cleanup(void); CURL *curl_easy_init(void); void curl_easy_cleanup(CURL *);',
      'CURLcode curl_easy_setopt(CURL *, CURLoption, ...); CURLcode curl_easy_perform(CURL *); const char *curl_easy_strerror(CURLcode);',
      'struct curl_slist *curl_slist_append(struct curl_slist *, const char *); void curl_slist_free_all(struct curl_slist *);',
    ].join('\n'));
  }
  return include;
}

describe.runIf(enabled)('playground snippets compile', () => {
  it.runIf(has('bash'))('curl (bash -n)', () => {
    for (const variant of variants('curl', 'raw')) {
      const file = join(dir, `${variant.name}.sh`);
      writeFileSync(file, variant.code);
      run('bash', ['-n', file]);
    }
    // The body it writes, from the image files, is the one the page sends.
    const images = join(dir, 'curl-images');
    mkdirSync(images, { recursive: true });
    writeImages(images);
    for (const [at, shown] of [[4, imageRequest], [6, audioRequest]] as const) {
      const code = variants('curl', 'raw')[at].code;
      writeFileSync(join(images, 'body.sh'), code.slice(0, code.indexOf('\ncurl ')));
      run('bash', ['body.sh'], images);
      expect(JSON.parse(execFileSync('cat', [join(images, 'request.json')], { encoding: 'utf8' }))).toEqual(requestBody(shown));
    }
  });

  it.runIf(has('python3'))('Python (py_compile)', () => {
    for (const style of ['client', 'raw'] as const) {
      for (const variant of variants('python', style)) {
        const file = join(dir, `${variant.name}.py`);
        writeFileSync(file, variant.code);
        run('python3', ['-m', 'py_compile', file]);
      }
    }
    // The raw body is a Python literal equal to the JSON the gateway gets.
    const raw = variants('python', 'raw')[0].code;
    const literal = raw.slice(raw.indexOf('body = ') + 7, raw.indexOf('\nrequest = '));
    const parsed = execFileSync('python3', ['-c', 'import ast, json, sys; print(json.dumps(ast.literal_eval(sys.stdin.read())))'], { input: literal, encoding: 'utf8' });
    expect(JSON.parse(parsed).messages[1].content).toBe(hostile);
    const rawTools = variants('python', 'raw')[2].code;
    const toolsLiteral = rawTools.slice(rawTools.indexOf('body = ') + 7, rawTools.indexOf('\nrequest = '));
    const toolsParsed = execFileSync('python3', ['-c', 'import ast, json, sys; print(json.dumps(ast.literal_eval(sys.stdin.read())))'], { input: toolsLiteral, encoding: 'utf8' });
    expect(JSON.parse(toolsParsed)).toEqual(requestBody(toolRequest));
    // With images, the body it builds from the image files is the one the page sends.
    const images = join(dir, 'python-images');
    mkdirSync(images, { recursive: true });
    writeImages(images);
    for (const [at, shown] of [[4, imageRequest], [6, audioRequest]] as const) {
      const rawImages = variants('python', 'raw')[at].code;
      writeFileSync(join(images, 'body.py'), `${rawImages.slice(0, rawImages.indexOf('\nrequest = '))}\nprint(json.dumps(body))\n`);
      const built = execFileSync('python3', ['body.py'], { cwd: images, encoding: 'utf8' });
      expect(JSON.parse(built)).toEqual(requestBody(shown));
    }
  });

  it('JavaScript (node --check)', () => {
    for (const variant of variants('javascript', 'raw')) {
      const file = join(dir, `${variant.name}.mjs`);
      writeFileSync(file, variant.code);
      run(process.execPath, ['--check', file]);
    }
    // With images, the body it sends, from the image files, is the page's.
    const images = join(dir, 'javascript-images');
    mkdirSync(images, { recursive: true });
    writeImages(images);
    // A stand-in for fetch prints the body it was given.
    const fetchStub = 'globalThis.fetch = async (url, init) => { console.log(init.body); process.exit(0); };';
    for (const [at, shown] of [[4, imageRequest], [6, audioRequest]] as const) {
      const code = variants('javascript', 'raw')[at].code;
      const imports = code.match(/^import .*$/m)![0];
      writeFileSync(join(images, 'body.mjs'), `${imports}\n${fetchStub}\n${code.replace(`${imports}\n`, '')}`);
      const sent = execFileSync(process.execPath, ['body.mjs'], { cwd: images, encoding: 'utf8' });
      expect(JSON.parse(sent)).toEqual(requestBody(shown));
    }
  });

  it.runIf(has('cargo'))('Rust (cargo check --offline)', () => {
    for (const style of ['client', 'raw'] as const) {
      const crate = join(dir, `rust_${style}`);
      mkdirSync(join(crate, 'src', 'bin'), { recursive: true });
      const dependencies = style === 'client'
        ? `qucelerate-ai-gateway = { path = ${JSON.stringify(join(repo, 'clients/rust'))} }\ntokio = { version = "1", features = ["macros", "rt-multi-thread"] }\nfutures-util = "0.3"\nserde_json = "1"\n`
        : 'reqwest = { version = "0.12", default-features = false, features = ["blocking", "json", "rustls-tls"] }\nserde_json = "1"\n';
      writeFileSync(join(crate, 'Cargo.toml'), `[package]\nname = "check_${style}"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n\n[dependencies]\n${dependencies}`);
      for (const variant of variants('rust', style)) writeFileSync(join(crate, 'src', 'bin', `${variant.name}.rs`), variant.code);
      run('cargo', ['check', '--offline', '--quiet', '--bins'], crate);
    }
  }, 900_000);

  it.runIf(has('go'))('Go (go vet)', () => {
    for (const style of ['client', 'raw'] as const) {
      for (const variant of variants('go', style)) {
        const module = join(dir, variant.name);
        mkdirSync(module, { recursive: true });
        writeFileSync(join(module, 'main.go'), variant.code);
        writeFileSync(join(module, 'go.mod'), `module check\n\ngo 1.22\n${style === 'client' ? `\nrequire github.com/qucelerate/ai-gateway/clients/go v0.0.0\nreplace github.com/qucelerate/ai-gateway/clients/go => ${join(repo, 'clients/go')}\n` : ''}`);
        run('go', ['vet', '.'], module);
      }
    }
  });

  it.runIf(has('javac'))('Java raw HTTP (javac)', () => {
    for (const variant of variants('java', 'raw')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, 'Chat.java'), variant.code);
      run('javac', ['-d', folder, join(folder, 'Chat.java')]);
    }
  });

  it.runIf(has('mvn') && has('javac'))('Java client (javac against the built client)', () => {
    run('mvn', ['-q', '-DskipTests', 'package', 'dependency:build-classpath', `-Dmdep.outputFile=${join(dir, 'cp.txt')}`], join(repo, 'clients/java'));
    const classpath = `${join(repo, 'clients/java/target/classes')}:${execFileSync('cat', [join(dir, 'cp.txt')], { encoding: 'utf8' }).trim()}`;
    for (const variant of variants('java', 'client')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, 'Chat.java'), variant.code);
      run('javac', ['-cp', classpath, '-d', folder, join(folder, 'Chat.java')]);
    }
  });

  it.runIf(has('g++'))('C++ client (g++ -fsyntax-only)', () => {
    for (const variant of variants('cpp', 'client')) {
      const file = join(dir, `${variant.name}.cpp`);
      writeFileSync(file, variant.code);
      run('g++', ['-std=c++17', '-Wall', '-Wtrigraphs', '-Werror', '-fsyntax-only', '-I', join(repo, 'clients/c/include'), file]);
    }
  });

  it.runIf(has('gcc'))('C raw HTTP (gcc -fsyntax-only, strict C11 so trigraphs apply)', () => {
    const include = curlHeaders();
    for (const variant of [...variants('cpp', 'raw'), ...imageVariants('cpp'), ...audioVariants('cpp')]) {
      const file = join(dir, `${variant.name}.c`);
      writeFileSync(file, variant.code);
      run('gcc', ['-std=c11', '-Wall', '-Wextra', '-Werror', '-fsyntax-only', '-I', include, file]);
    }
  });
});

// Image generation (D-037): raw HTTP in every language, for a default
// request and one with every option and a hostile prompt.
const imageGenerationRequests: ImageGenerationRequest[] = [
  { model: 'draw', prompt: 'A lighthouse at dusk' },
  { model: 'draw-"x"', prompt: hostile, n: 2, size: '1024x1024', quality: 'hd', output_format: 'jpeg' },
];
const imageVariants = (language: Language, style: CodeStyle = 'raw') => imageGenerationRequests.map((request, at) => ({
  name: `images_${language}_${style}_${at}`,
  request,
  code: imageGenerationSnippet(language, style, request, base).code,
}));

describe.runIf(enabled)('playground image generation snippets compile', () => {
  it.runIf(has('bash'))('curl (bash -n)', () => {
    for (const variant of imageVariants('curl')) {
      const file = join(dir, `${variant.name}.sh`);
      writeFileSync(file, variant.code);
      run('bash', ['-n', file]);
      // The body curl sends is the request: a stand-in for curl prints it.
      const stub = 'curl() { while [ $# -gt 0 ]; do if [ "$1" = -d ]; then printf %s "$2"; return; fi; shift; done; }\nuuidgen() { echo key; }\n';
      const data = execFileSync('bash', ['-c', `${stub}${variant.code.slice(0, variant.code.indexOf('\njq ')).replace(/\\\n *> response\.json$/, '')}`], { encoding: 'utf8' });
      expect(JSON.parse(data)).toEqual(variant.request);
    }
  });

  it.runIf(has('python3'))('Python (py_compile, and its body)', () => {
    for (const variant of imageVariants('python', 'client')) {
      const file = join(dir, `${variant.name}.py`);
      writeFileSync(file, variant.code);
      run('python3', ['-m', 'py_compile', file]);
    }
    for (const variant of imageVariants('python')) {
      const file = join(dir, `${variant.name}.py`);
      writeFileSync(file, variant.code);
      run('python3', ['-m', 'py_compile', file]);
      const literal = variant.code.slice(variant.code.indexOf('body = ') + 7, variant.code.indexOf('\nrequest = '));
      const parsed = execFileSync('python3', ['-c', 'import ast, json, sys; print(json.dumps(ast.literal_eval(sys.stdin.read())))'], { input: literal, encoding: 'utf8' });
      expect(JSON.parse(parsed)).toEqual(variant.request);
    }
  });

  it('JavaScript (node --check)', () => {
    for (const variant of imageVariants('javascript')) {
      const file = join(dir, `${variant.name}.mjs`);
      writeFileSync(file, variant.code);
      run(process.execPath, ['--check', file]);
    }
  });

  it.runIf(has('cargo'))('Rust (cargo check --offline)', () => {
    for (const style of ['client', 'raw'] as const) {
      const crate = join(dir, `rust_images_${style}`);
      mkdirSync(join(crate, 'src', 'bin'), { recursive: true });
      const dependencies = style === 'client'
        ? `qucelerate-ai-gateway = { path = ${JSON.stringify(join(repo, 'clients/rust'))} }\ntokio = { version = "1", features = ["macros", "rt-multi-thread"] }\n`
        : 'reqwest = { version = "0.12", default-features = false, features = ["blocking", "json", "rustls-tls"] }\nserde_json = "1"\n';
      writeFileSync(join(crate, 'Cargo.toml'), `[package]\nname = "check_images_${style}"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n\n[dependencies]\n${dependencies}`);
      for (const variant of imageVariants('rust', style)) writeFileSync(join(crate, 'src', 'bin', `${variant.name}.rs`), variant.code);
      run('cargo', ['check', '--offline', '--quiet', '--bins'], crate);
    }
  }, 900_000);

  it.runIf(has('go'))('Go (go vet)', () => {
    for (const style of ['client', 'raw'] as const) {
      for (const variant of imageVariants('go', style)) {
        const module = join(dir, variant.name);
        mkdirSync(module, { recursive: true });
        writeFileSync(join(module, 'main.go'), variant.code);
        writeFileSync(join(module, 'go.mod'), `module check\n\ngo 1.22\n${style === 'client' ? `\nrequire github.com/qucelerate/ai-gateway/clients/go v0.0.0\nreplace github.com/qucelerate/ai-gateway/clients/go => ${join(repo, 'clients/go')}\n` : ''}`);
        run('go', ['vet', '.'], module);
      }
    }
  });

  it.runIf(has('javac'))('Java raw HTTP (javac)', () => {
    for (const variant of imageVariants('java')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, 'Images.java'), variant.code);
      run('javac', ['-d', folder, join(folder, 'Images.java')]);
    }
  });

  // The client's classes as built in clients/java (target/classes), where
  // they are; else Maven builds them.
  it.runIf(has('javac') && (existsSync(join(repo, 'clients/java/target/classes/com/qucelerate/aigateway/GatewayClient.class')) || has('mvn')))('Java client (javac against the built client)', () => {
    const classes = join(repo, 'clients/java/target/classes');
    if (!existsSync(join(classes, 'com/qucelerate/aigateway/GatewayClient.class'))) run('mvn', ['-q', '-DskipTests', 'compile'], join(repo, 'clients/java'));
    for (const variant of imageVariants('java', 'client')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, 'Images.java'), variant.code);
      run('javac', ['-cp', classes, '-d', folder, join(folder, 'Images.java')]);
    }
  });

  it.runIf(has('g++'))('C++ client (g++ -fsyntax-only)', () => {
    for (const variant of imageVariants('cpp', 'client')) {
      const file = join(dir, `${variant.name}.cpp`);
      writeFileSync(file, variant.code);
      run('g++', ['-std=c++17', '-Wall', '-Wtrigraphs', '-Werror', '-fsyntax-only', '-I', join(repo, 'clients/c/include'), file]);
    }
  });
});

// Transcription and speech (D-038): every language in both styles, for a
// default request and one with every option and hostile text.
const transcriptionRequests: TranscriptionRequest[] = [
  { model: 'hear', fileName: 'clip.wav' },
  { model: 'hear-"x"', fileName: 'clip.mp3', language: 'en', prompt: hostile, temperature: 0.2 },
];
const speechRequests: SpeechRequest[] = [
  { model: 'say', input: 'Hello', voice: 'alloy' },
  { model: 'say-"x"', input: hostile, voice: 'Ko"re', instructions: hostile, speed: 1.5, response_format: 'wav' },
];
const audioVariants = (language: Language, style: CodeStyle = 'raw') => [
  ...transcriptionRequests.map((request, at) => ({ name: `transcribe_${language}_${style}_${at}`, kind: 'Transcribe', code: transcriptionSnippet(language, style, request, base).code })),
  ...speechRequests.map((request, at) => ({ name: `speech_${language}_${style}_${at}`, kind: 'Speech', code: speechSnippet(language, style, request, base).code })),
];

describe.runIf(enabled)('playground audio snippets compile', () => {
  it.runIf(has('bash'))('curl (bash -n, and the form and body it sends)', () => {
    for (const variant of audioVariants('curl')) {
      const file = join(dir, `${variant.name}.sh`);
      writeFileSync(file, variant.code);
      run('bash', ['-n', file]);
    }
    // A stand-in for curl prints its arguments, each ended by a NUL.
    const stub = 'curl() { printf "%s\\0" "$@"; }\nuuidgen() { echo key; }\ngrep() { :; }\n';
    const heard = execFileSync('bash', ['-c', `${stub}${transcriptionSnippet('curl', 'raw', transcriptionRequests[1], base).code}`], { encoding: 'utf8' }).split('\0');
    expect(heard.slice(heard.indexOf('-F'), heard.indexOf('-F') + 4)).toEqual(['-F', 'file=@clip.mp3', '--form-string', 'model=hear-"x"']);
    expect(heard).toContain(`prompt=${hostile}`);
    const spoken = execFileSync('bash', ['-c', `${stub}${speechSnippet('curl', 'raw', speechRequests[1], base).code}`], { encoding: 'utf8' }).split('\0');
    expect(JSON.parse(spoken[spoken.indexOf('-d') + 1] ?? '')).toEqual(speechRequests[1]);
  });

  it.runIf(has('python3'))('Python (py_compile)', () => {
    for (const style of ['client', 'raw'] as const) {
      for (const variant of audioVariants('python', style)) {
        const file = join(dir, `${variant.name}.py`);
        writeFileSync(file, variant.code);
        run('python3', ['-m', 'py_compile', file]);
      }
    }
  });

  it('JavaScript (node --check)', () => {
    for (const variant of audioVariants('javascript')) {
      const file = join(dir, `${variant.name}.mjs`);
      writeFileSync(file, variant.code);
      run(process.execPath, ['--check', file]);
    }
  });

  it.runIf(has('cargo'))('Rust (cargo check --offline)', () => {
    for (const style of ['client', 'raw'] as const) {
      const crate = join(dir, `rust_audio_${style}`);
      mkdirSync(join(crate, 'src', 'bin'), { recursive: true });
      const dependencies = style === 'client'
        ? `qucelerate-ai-gateway = { path = ${JSON.stringify(join(repo, 'clients/rust'))} }\ntokio = { version = "1", features = ["macros", "rt-multi-thread"] }\n`
        : 'reqwest = { version = "0.12", default-features = false, features = ["blocking", "json", "rustls-tls"] }\nserde_json = "1"\n';
      writeFileSync(join(crate, 'Cargo.toml'), `[package]\nname = "check_audio_${style}"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n\n[dependencies]\n${dependencies}`);
      for (const variant of audioVariants('rust', style)) writeFileSync(join(crate, 'src', 'bin', `${variant.name}.rs`), variant.code);
      run('cargo', ['check', '--offline', '--quiet', '--bins'], crate);
    }
  }, 900_000);

  it.runIf(has('go'))('Go (go vet)', () => {
    for (const style of ['client', 'raw'] as const) {
      for (const variant of audioVariants('go', style)) {
        const module = join(dir, variant.name);
        mkdirSync(module, { recursive: true });
        writeFileSync(join(module, 'main.go'), variant.code);
        writeFileSync(join(module, 'go.mod'), `module check\n\ngo 1.22\n${style === 'client' ? `\nrequire github.com/qucelerate/ai-gateway/clients/go v0.0.0\nreplace github.com/qucelerate/ai-gateway/clients/go => ${join(repo, 'clients/go')}\n` : ''}`);
        run('go', ['vet', '.'], module);
      }
    }
  });

  it.runIf(has('javac'))('Java raw HTTP (javac)', () => {
    for (const variant of audioVariants('java')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, `${variant.kind}.java`), variant.code);
      run('javac', ['-d', folder, join(folder, `${variant.kind}.java`)]);
    }
  });

  it.runIf(has('javac') && has('mvn'))('Java client (javac against the built client)', () => {
    // Built afresh: the audio classes are newer than any earlier build.
    run('mvn', ['-q', '-DskipTests', 'compile'], join(repo, 'clients/java'));
    const classes = join(repo, 'clients/java/target/classes');
    for (const variant of audioVariants('java', 'client')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, `${variant.kind}.java`), variant.code);
      run('javac', ['-cp', classes, '-d', folder, join(folder, `${variant.kind}.java`)]);
    }
  });

  it.runIf(has('g++'))('C++ client (g++ -fsyntax-only)', () => {
    for (const variant of audioVariants('cpp', 'client')) {
      const file = join(dir, `${variant.name}.cpp`);
      writeFileSync(file, variant.code);
      run('g++', ['-std=c++17', '-Wall', '-Wtrigraphs', '-Werror', '-fsyntax-only', '-I', join(repo, 'clients/c/include'), file]);
    }
  });
});

// Realtime voice (D-039): minting a client secret in every language and
// style, with a default and a hostile alias; and the two session examples.
const secretRequests: ClientSecretRequest[] = [{ model: 'voice' }, { model: hostile, expires_in: 600 }];
const secretVariants = (language: Language, style: CodeStyle = 'raw') => secretRequests.map((request, at) => ({
  name: `secret_${language}_${style}_${at}`,
  request,
  code: clientSecretSnippet(language, style, request, base).code,
}));
const connectVariants = (kind: ConnectKind) => ['voice', hostile].map((model, at) => ({
  name: `connect_${kind}_${at}`,
  model,
  code: connectSnippet(kind, model, 'ma"rin', base).code,
}));

describe.runIf(enabled)('playground realtime snippets compile', () => {
  it.runIf(has('bash'))('curl (bash -n, and the body it sends)', () => {
    const stub = 'curl() { while [ $# -gt 0 ]; do if [ "$1" = -d ]; then printf %s "$2"; return; fi; shift; done; }\n';
    for (const variant of secretVariants('curl')) {
      const file = join(dir, `${variant.name}.sh`);
      writeFileSync(file, variant.code);
      run('bash', ['-n', file]);
      const sent = execFileSync('bash', ['-c', `${stub}${variant.code}`], { encoding: 'utf8' });
      expect(JSON.parse(sent)).toEqual(variant.request);
    }
  });

  it.runIf(has('python3'))('Python (py_compile, and the body)', () => {
    for (const style of ['client', 'raw'] as const) {
      for (const variant of secretVariants('python', style)) {
        const file = join(dir, `${variant.name}.py`);
        writeFileSync(file, variant.code);
        run('python3', ['-m', 'py_compile', file]);
      }
    }
    for (const variant of secretVariants('python')) {
      const literal = variant.code.slice(variant.code.indexOf('body = ') + 7, variant.code.indexOf('\nrequest ='));
      const parsed = execFileSync('python3', ['-c', 'import ast, json, sys; print(json.dumps(ast.literal_eval(sys.stdin.read())))'], { input: literal, encoding: 'utf8' });
      expect(JSON.parse(parsed)).toEqual(variant.request);
    }
    for (const variant of connectVariants('python')) {
      const file = join(dir, `${variant.name}.py`);
      writeFileSync(file, variant.code);
      run('python3', ['-m', 'py_compile', file]);
    }
  });

  it('JavaScript (node --check, and the body)', () => {
    for (const variant of [...secretVariants('javascript'), ...connectVariants('browser')]) {
      const file = join(dir, `${variant.name}.mjs`);
      writeFileSync(file, variant.code);
      run(process.execPath, ['--check', file]);
    }
    const fetchStub = 'globalThis.fetch = async (url, init) => { console.log(init.body); process.exit(0); };';
    for (const variant of secretVariants('javascript')) {
      const file = join(dir, `${variant.name}_body.mjs`);
      writeFileSync(file, `${fetchStub}\n${variant.code}`);
      expect(JSON.parse(execFileSync(process.execPath, [file], { encoding: 'utf8' }))).toEqual(variant.request);
    }
    // The browser example offers the secret and asks for the voice.
    const opened = 'globalThis.fetch = async () => ({ json: async () => ({ value: "gwrt_x" }) });\n'
      + 'globalThis.WebSocket = class { constructor(url, protocols) { console.log(JSON.stringify({ url, protocols })); process.exit(0); } };\n';
    for (const variant of connectVariants('browser')) {
      const file = join(dir, `${variant.name}_run.mjs`);
      writeFileSync(file, `${opened}${variant.code}`);
      const { url, protocols } = JSON.parse(execFileSync(process.execPath, [file], { encoding: 'utf8' }));
      expect(new URL(url).searchParams.get('model')).toBe(variant.model);
      expect(protocols).toEqual(['realtime', 'gateway-client-secret.gwrt_x']);
    }
  });

  it.runIf(has('cargo'))('Rust (cargo check --offline)', () => {
    for (const style of ['client', 'raw'] as const) {
      const crate = join(dir, `rust_realtime_${style}`);
      mkdirSync(join(crate, 'src', 'bin'), { recursive: true });
      const dependencies = style === 'client'
        ? `qucelerate-ai-gateway = { path = ${JSON.stringify(join(repo, 'clients/rust'))} }\ntokio = { version = "1", features = ["macros", "rt-multi-thread"] }\n`
        : 'reqwest = { version = "0.12", default-features = false, features = ["blocking", "json", "rustls-tls"] }\nserde_json = "1"\n';
      writeFileSync(join(crate, 'Cargo.toml'), `[package]\nname = "check_realtime_${style}"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n\n[dependencies]\n${dependencies}`);
      for (const variant of secretVariants('rust', style)) writeFileSync(join(crate, 'src', 'bin', `${variant.name}.rs`), variant.code);
      run('cargo', ['check', '--offline', '--quiet', '--bins'], crate);
    }
  }, 900_000);

  it.runIf(has('go'))('Go (go vet)', () => {
    for (const style of ['client', 'raw'] as const) {
      for (const variant of secretVariants('go', style)) {
        const module = join(dir, variant.name);
        mkdirSync(module, { recursive: true });
        writeFileSync(join(module, 'main.go'), variant.code);
        writeFileSync(join(module, 'go.mod'), `module check\n\ngo 1.22\n${style === 'client' ? `\nrequire github.com/qucelerate/ai-gateway/clients/go v0.0.0\nreplace github.com/qucelerate/ai-gateway/clients/go => ${join(repo, 'clients/go')}\n` : ''}`);
        run('go', ['vet', '.'], module);
      }
    }
  });

  it.runIf(has('javac'))('Java raw HTTP (javac)', () => {
    for (const variant of secretVariants('java')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, 'ClientSecret.java'), variant.code);
      run('javac', ['-d', folder, join(folder, 'ClientSecret.java')]);
    }
  });

  // The client is compiled here from its sources, against the dependencies
  // Maven resolves, so nothing is built inside clients/java.
  it.runIf(has('javac') && has('mvn'))('Java client (javac against the client’s sources)', () => {
    const classpathFile = join(dir, 'realtime-cp.txt');
    run('mvn', ['-q', 'dependency:build-classpath', `-Dmdep.outputFile=${classpathFile}`], join(repo, 'clients/java'));
    const dependencies = execFileSync('cat', [classpathFile], { encoding: 'utf8' }).trim();
    const classes = join(dir, 'java-client-classes');
    mkdirSync(classes, { recursive: true });
    const sources = execFileSync('find', [join(repo, 'clients/java/src/main/java'), '-name', '*.java'], { encoding: 'utf8' }).trim().split('\n');
    run('javac', ['-cp', dependencies, '-d', classes, ...sources]);
    for (const variant of secretVariants('java', 'client')) {
      const folder = join(dir, variant.name);
      mkdirSync(folder, { recursive: true });
      writeFileSync(join(folder, 'ClientSecret.java'), variant.code);
      run('javac', ['-cp', `${classes}:${dependencies}`, '-d', folder, join(folder, 'ClientSecret.java')]);
    }
  }, 900_000);

  it.runIf(has('g++'))('C++ client (g++ -fsyntax-only)', () => {
    for (const variant of secretVariants('cpp', 'client')) {
      const file = join(dir, `${variant.name}.cpp`);
      writeFileSync(file, variant.code);
      run('g++', ['-std=c++17', '-Wall', '-Wtrigraphs', '-Werror', '-fsyntax-only', '-I', join(repo, 'clients/c/include'), file]);
    }
  });

  it.runIf(has('gcc'))('C raw HTTP (gcc -fsyntax-only, strict C11)', () => {
    const include = curlHeaders();
    for (const variant of secretVariants('cpp')) {
      const file = join(dir, `${variant.name}.c`);
      writeFileSync(file, variant.code);
      run('gcc', ['-std=c11', '-Wall', '-Wextra', '-Werror', '-fsyntax-only', '-I', include, file]);
    }
  });
});
