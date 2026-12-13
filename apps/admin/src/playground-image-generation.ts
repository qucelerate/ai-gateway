// The playground's images mode (D-037): the aliases routed for image
// generation, with the sizes and qualities their deployments offer, the call
// to the public image generation API (with an ordinary `gw_` key, never the
// admin session) and the code that makes it.

import type { CatalogDeployment, CatalogPrice, CatalogRoute, ImageOption } from './api';
import { PYTHON_CLIENT_VERSION, RUST_CLIENT_VERSION, JAVA_CLIENT_VERSION, GO_MODULE_VERSION } from './client-versions';
import { InferenceError, estimateCost, type Usage } from './playground-api';
import {
  cString, goRawString, javaString, jsonString, languages, rustString, shellQuoted, syntaxOf,
  type CodeStyle, type Language, type Snippet,
} from './playground-code';

export const IMAGES_PATH = '/api/inference/v1/images/generations';
/** Longest prompt, in characters. */
export const MAX_IMAGE_PROMPT = 32_000;
/** Most images one request makes. */
export const MAX_IMAGES_PER_REQUEST = 4;

export type ImageFormat = 'png' | 'jpeg' | 'webp';
export const imageFormats: readonly ImageFormat[] = ['png', 'jpeg', 'webp'];

/** An alias routed for image generation, with its preferred deployment's
 * options and price. */
export type ImageGenerationModel = {
  alias: string;
  model: string;
  deploymentName: string;
  location: string | null;
  deployments: number;
  /** The sizes and qualities the alias offers, the first its default: those
   * every deployment it routes to lists, in the preferred one's order. */
  options: ImageOption[];
  price: CatalogPrice | null;
};

const sameOption = (a: { size: string; quality: string }, b: { size: string; quality: string }) => a.size === b.size && a.quality === b.quality;

/** Image generation aliases of a release, by alias. An alias routed to
 * several deployments (D-023) shows its preferred one: lowest priority, then
 * highest weight; it offers only the options all of them list, as the
 * gateway refuses the others. */
export function imageModels(routes: CatalogRoute[], deployments: CatalogDeployment[]): ImageGenerationModel[] {
  const byId = new Map(deployments.map(deployment => [deployment.id, deployment]));
  const models = new Map<string, ImageGenerationModel & { rank: [number, number]; ids: Set<string>; offered: ImageOption[][] }>();
  for (const route of routes) {
    if (route.operation !== 'image_generation') continue;
    const deployment = byId.get(route.deployment_id);
    const operation = deployment?.operations.find(item => item.operation === 'image_generation');
    const options = operation?.capability?.image_options ?? [];
    const price = operation?.price ?? null;
    const rank: [number, number] = [route.priority ?? 1, -(route.weight ?? 1)];
    const existing = models.get(route.alias);
    const ids = existing?.ids ?? new Set<string>();
    const offered = existing?.offered ?? [];
    if (!ids.has(route.deployment_id)) offered.push(options);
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
      location: deployment?.location ?? null,
      deployments: ids.size,
      options,
      price,
      rank,
      ids,
      offered,
    });
  }
  return [...models.values()]
    .map(({ rank: _rank, ids: _ids, offered, options, ...model }) => ({
      ...model,
      options: options.filter(option => offered.every(list => list.some(other => sameOption(option, other)))),
    }))
    .sort((a, b) => a.alias.localeCompare(b.alias));
}

/** What an image generation request sends. `size` and `quality` are left out
 * for the alias's default; `output_format` for PNG. */
export type ImageGenerationRequest = {
  model: string;
  prompt: string;
  n?: number;
  size?: string;
  quality?: string;
  output_format?: ImageFormat;
};

/** The images form as the pane holds it. `option` is the index of the
 * chosen size and quality, or -1 for the alias's default. */
export type ImageGenerationForm = { alias: string; prompt: string; n: string; option: number; format: ImageFormat };

/** The request the form makes, or why it cannot be sent. */
export function imageGenerationRequest(form: ImageGenerationForm, model: ImageGenerationModel | undefined): { request: ImageGenerationRequest; error?: string } {
  const n = Number(form.n);
  const chosen = model?.options[form.option];
  const request: ImageGenerationRequest = {
    model: form.alias,
    prompt: form.prompt,
    ...(Number.isInteger(n) && n !== 1 ? { n } : {}),
    ...(chosen ? { size: chosen.size, quality: chosen.quality } : {}),
    ...(form.format !== 'png' ? { output_format: form.format } : {}),
  };
  if (!form.prompt.trim()) return { request, error: 'Describe the image to make.' };
  if ([...form.prompt].length > MAX_IMAGE_PROMPT) return { request, error: `A prompt is at most ${MAX_IMAGE_PROMPT.toLocaleString('en')} characters.` };
  if (!/^\d+$/.test(form.n.trim()) || n < 1 || n > MAX_IMAGES_PER_REQUEST) return { request, error: `Make 1 to ${MAX_IMAGES_PER_REQUEST} images.` };
  return { request };
}

/** One image made, as a `data:` URL to show and save. */
export type GeneratedImage = { dataUrl: string; mediaType: string; bytes: number; revisedPrompt?: string };

export type ImageGenerationResult = {
  images: GeneratedImage[];
  usage: Usage | null;
  model: string | null;
  requestId: string | null;
  totalMs: number;
};

const formatTypes: Record<ImageFormat, string> = { png: 'image/png', jpeg: 'image/jpeg', webp: 'image/webp' };

/** The decoded size of standard base64. */
const decodedBytes = (base64: string) => Math.floor((base64.length * 3) / 4) - (base64.endsWith('==') ? 2 : base64.endsWith('=') ? 1 : 0);

/** The media type base64 image data is, by its first bytes. */
function mediaTypeOf(base64: string, requested: ImageFormat): string {
  if (base64.startsWith('iVBORw0KGgo')) return 'image/png';
  if (base64.startsWith('/9j/')) return 'image/jpeg';
  if (base64.startsWith('UklGR')) return 'image/webp';
  return formatTypes[requested];
}

/** Sends one image generation request with `apiKey`. */
export async function sendImageGeneration(
  apiKey: string,
  request: ImageGenerationRequest,
  { signal, now = () => performance.now() }: { signal?: AbortSignal; now?: () => number } = {},
): Promise<ImageGenerationResult> {
  const started = now();
  let response: Response;
  try {
    response = await fetch(IMAGES_PATH, {
      method: 'POST',
      // The admin session must never reach the inference API (D-007).
      credentials: 'omit',
      cache: 'no-store',
      headers: {
        Authorization: `Bearer ${apiKey}`,
        'Content-Type': 'application/json',
        Accept: 'application/json',
        'Idempotency-Key': crypto.randomUUID(),
      },
      body: JSON.stringify(request),
      signal,
    });
  } catch (caught) {
    if (caught instanceof DOMException && caught.name === 'AbortError') throw caught;
    throw new InferenceError(0, 'network_error', 'The gateway could not be reached.', null);
  }
  const requestId = response.headers.get('X-Request-Id');
  if (!response.ok) {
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
    throw new InferenceError(response.status, code, detail, requestId ?? problemId);
  }
  const body = await response.json() as { model?: string; data?: { b64_json?: string; revised_prompt?: string }[]; usage?: Usage };
  const images = (body.data ?? []).filter(item => item.b64_json).map(item => {
    const mediaType = mediaTypeOf(item.b64_json!, request.output_format ?? 'png');
    return {
      dataUrl: `data:${mediaType};base64,${item.b64_json}`,
      mediaType,
      bytes: decodedBytes(item.b64_json!),
      ...(item.revised_prompt ? { revisedPrompt: item.revised_prompt } : {}),
    };
  });
  return { images, usage: body.usage ?? null, model: body.model ?? null, requestId, totalMs: now() - started };
}

/** What a reply cost, in money units, by the preferred deployment's price:
 * per image at the size and quality it took (the default when the request
 * named none) plus its input tokens, or by tokens. Null when unknown. */
export function imageGenerationCost(
  usage: Usage | null,
  price: CatalogPrice | null,
  option: ImageOption | undefined,
): number | null {
  if (!usage || !price) return null;
  if (!price.image_prices?.length) return estimateCost(usage, price);
  const perImage = option && price.image_prices.find(item => sameOption(item, option));
  if (!perImage) return null;
  return (usage.images ?? 0) * perImage.minor_per_image + usage.input_tokens * price.input_minor_per_token;
}

/** The file name an image is saved under. */
export const imageFileName = (index: number, mediaType: string) => `image-${index + 1}.${mediaType === 'image/jpeg' ? 'jpg' : mediaType.replace('image/', '')}`;

// ----------------------------------------------------------------- code

/** The languages image generation code is shown in: all of chat's. */
export const imageGenerationLanguages = languages;

/** Code for one language: `url` is the endpoint, `base` the gateway's
 * address a client is made with. */
type ImageGenerator = (request: ImageGenerationRequest, url: string, base: string) => { setup: string; code: string };

const REPO = 'https://github.com/qucelerate/ai-gateway';
/** A builder chain's lines, ended with a semicolon. */
const statement = (lines: string[]) => [...lines.slice(0, -1), `${lines.at(-1)};`];

/** Client-library code, by language, where a client makes images: every
 * language but curl and JavaScript, which have no client. */
const clientGenerators: Partial<Record<Language, ImageGenerator>> = {
  python: (request, _url, base) => {
    const options = [
      ...(request.n !== undefined ? [`n=${request.n}`] : []),
      ...(request.size !== undefined ? [`size=${jsonString(request.size)}`] : []),
      ...(request.quality !== undefined ? [`quality=${jsonString(request.quality)}`] : []),
      ...(request.output_format !== undefined ? [`output_format=${jsonString(request.output_format)}`] : []),
    ];
    return {
      setup: `pip install qucelerate-ai-gateway==${PYTHON_CLIENT_VERSION}  # Python 3.10+`,
      code: [
        'import os',
        '',
        'from qucelerate_ai_gateway import Client',
        '',
        `with Client(${jsonString(base)}, os.environ["GATEWAY_API_KEY"]) as client:`,
        '    response = client.image_generations(',
        `        ${jsonString(request.model)},`,
        `        ${jsonString(request.prompt)},`,
        ...options.map(option => `        ${option},`),
        '    )',
        'for number, image in enumerate(response.data, 1):',
        `    with open(f"image-{number}.${extension(request)}", "wb") as file:`,
        '        file.write(image.bytes())',
        '    if image.revised_prompt:',
        '        print(number, image.revised_prompt)',
        'print("usage:", response.usage)',
      ].join('\n'),
    };
  },
  rust: (request, _url, base) => {
    const formats = { png: 'Png', jpeg: 'Jpeg', webp: 'Webp' } as const;
    return {
      setup: [
        '# Cargo.toml',
        '[dependencies]',
        `qucelerate-ai-gateway = "=${RUST_CLIENT_VERSION}"`,
        'tokio = { version = "1", features = ["macros", "rt-multi-thread"] }',
      ].join('\n'),
      code: [
        `use qucelerate_ai_gateway::{Client, ImageGenerationRequest${request.output_format !== undefined ? ', ImageOutputFormat' : ''}};`,
        '',
        '#[tokio::main]',
        'async fn main() -> Result<(), Box<dyn std::error::Error>> {',
        `    let client = Client::builder(${rustString(base)})`,
        '        .api_key(std::env::var("GATEWAY_API_KEY")?)',
        '        .build()?;',
        ...statement([
          `    let request = ImageGenerationRequest::new(${rustString(request.model)}, ${rustString(request.prompt)})`,
          ...(request.n !== undefined ? [`        .n(${request.n})`] : []),
          ...(request.size !== undefined ? [`        .size(${rustString(request.size)})`] : []),
          ...(request.quality !== undefined ? [`        .quality(${rustString(request.quality)})`] : []),
          ...(request.output_format !== undefined ? [`        .output_format(ImageOutputFormat::${formats[request.output_format]})`] : []),
        ]),
        '    let response = client.image_generations(&request).await?;',
        '    for (index, image) in response.data.iter().enumerate() {',
        `        std::fs::write(format!("image-{}.${extension(request)}", index + 1), image.bytes()?)?;`,
        '        if let Some(revised) = &image.revised_prompt {',
        '            println!("{} {}", index + 1, revised);',
        '        }',
        '    }',
        '    println!("usage: {:?}", response.usage);',
        '    Ok(())',
        '}',
      ].join('\n'),
    };
  },
  go: (request, _url, base) => {
    const formats = { png: 'gateway.ImageFormatPNG', jpeg: 'gateway.ImageFormatJPEG', webp: 'gateway.ImageFormatWebP' } as const;
    return {
      setup: `go get github.com/qucelerate/ai-gateway/clients/go@${GO_MODULE_VERSION}  # Go 1.22+`,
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
        '\tif err != nil {',
        '\t\tlog.Fatal(err)',
        '\t}',
        '\tresponse, err := client.ImageGenerations(context.Background(), gateway.ImageGenerationRequest{',
        `\t\tModel:  ${jsonString(request.model)},`,
        `\t\tPrompt: ${jsonString(request.prompt)},`,
        ...(request.n !== undefined ? [`\t\tN: gateway.Int(${request.n}),`] : []),
        ...(request.size !== undefined ? [`\t\tSize: ${jsonString(request.size)},`] : []),
        ...(request.quality !== undefined ? [`\t\tQuality: ${jsonString(request.quality)},`] : []),
        ...(request.output_format !== undefined ? [`\t\tOutputFormat: ${formats[request.output_format]},`] : []),
        '\t})',
        '\tif err != nil {',
        '\t\tlog.Fatal(err)',
        '\t}',
        '\tfor index, image := range response.Data {',
        '\t\tdata, err := image.Bytes()',
        '\t\tif err != nil {',
        '\t\t\tlog.Fatal(err)',
        '\t\t}',
        `\t\tif err := os.WriteFile(fmt.Sprintf("image-%d.${extension(request)}", index+1), data, 0o644); err != nil {`,
        '\t\t\tlog.Fatal(err)',
        '\t\t}',
        '\t\tif image.RevisedPrompt != "" {',
        '\t\t\tfmt.Println(index+1, image.RevisedPrompt)',
        '\t\t}',
        '\t}',
        '\tif response.Usage != nil {',
        '\t\tfmt.Printf("usage: %+v\\n", *response.Usage)',
        '\t}',
        '}',
      ].join('\n'),
    };
  },
  java: (request, _url, base) => ({
    setup: `Java 17+. Depend on com.qucelerate:qucelerate-ai-gateway:${JAVA_CLIENT_VERSION} (Maven Central).`,
    code: [
      'import com.qucelerate.aigateway.GatewayClient;',
      'import com.qucelerate.aigateway.ImageGenerationRequest;',
      'import com.qucelerate.aigateway.ImageGenerationResponse;',
      'import java.nio.file.Files;',
      'import java.nio.file.Path;',
      '',
      'public class Images {',
      '    public static void main(String[] args) throws Exception {',
      `        GatewayClient client = GatewayClient.builder(${javaString(base)})`,
      '                .apiKey(System.getenv("GATEWAY_API_KEY"))',
      '                .build();',
      ...statement([
        `        ImageGenerationRequest request = new ImageGenerationRequest(${javaString(request.model)}, ${javaString(request.prompt)})`,
        ...(request.n !== undefined ? [`                .withN(${request.n})`] : []),
        ...(request.size !== undefined ? [`                .withSize(${javaString(request.size)})`] : []),
        ...(request.quality !== undefined ? [`                .withQuality(${javaString(request.quality)})`] : []),
        ...(request.output_format !== undefined ? [`                .withOutputFormat(${javaString(request.output_format)})`] : []),
      ]),
      '        ImageGenerationResponse response = client.imageGenerations(request);',
      '        for (int index = 0; index < response.data().size(); index++) {',
      '            ImageGenerationResponse.Image image = response.data().get(index);',
      `            Files.write(Path.of("image-" + (index + 1) + ".${extension(request)}"), image.bytes());`,
      '            if (image.revisedPrompt() != null) System.out.println((index + 1) + " " + image.revisedPrompt());',
      '        }',
      '        System.out.println("usage: " + response.usage());',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, _url, base) => ({
    setup: `C++17. Build and install the C client from ${REPO} (clients/c: cmake -B build && cmake --build build && cmake --install build), then link qucelerate::ai-gateway or pkg-config qucelerate-ai-gateway.`,
    code: [
      '#include <gateway/gateway.hpp>',
      '',
      '#include <cstdlib>',
      '#include <fstream>',
      '#include <iostream>',
      '#include <string>',
      '',
      'int main() {',
      '    const char *api_key = std::getenv("GATEWAY_API_KEY");',
      '    if (!api_key) {',
      '        std::cerr << "set GATEWAY_API_KEY\\n";',
      '        return 2;',
      '    }',
      '    try {',
      `        gateway::Client client({${cString(base)}, api_key});`,
      '        gateway::ImageRequest request;',
      `        request.model = ${cString(request.model)};`,
      `        request.prompt = ${cString(request.prompt)};`,
      ...(request.n !== undefined ? [`        request.n = ${request.n};`] : []),
      ...(request.size !== undefined ? [`        request.size = ${cString(request.size)};`] : []),
      ...(request.quality !== undefined ? [`        request.quality = ${cString(request.quality)};`] : []),
      ...(request.output_format !== undefined ? [`        request.output_format = ${cString(request.output_format)};`] : []),
      '        auto response = client.image_generations(request);',
      '        for (std::size_t index = 0; index < response.data.size(); index++) {',
      '            const auto &image = response.data[index];',
      `            std::ofstream file("image-" + std::to_string(index + 1) + ".${extension(request)}", std::ios::binary);`,
      '            file << image.bytes;',
      '            if (image.revised_prompt) std::cout << index + 1 << " " << *image.revised_prompt << "\\n";',
      '        }',
      '    } catch (const gateway::Error &error) {',
      '        std::cerr << error.what() << "\\n";',
      '        return 1;',
      '    }',
      '    return 0;',
      '}',
    ].join('\n'),
  }),
};

/** Whether a client library makes images in `language`. */
export const hasImageClient = (language: Language) => clientGenerators[language] !== undefined;

/** Code that makes the images `request` asks for. Each saves the images as
 * image-1.png and so on where it can decode them, or the response otherwise. */
export function imageGenerationSnippet(language: Language, style: CodeStyle, request: ImageGenerationRequest, baseUrl: string): Snippet {
  const url = `${baseUrl.replace(/\/+$/, '')}${IMAGES_PATH}`;
  const shown = request.prompt.trim() ? request : { ...request, prompt: 'A lighthouse at dusk, watercolour' };
  const client = style === 'client' ? clientGenerators[language] : undefined;
  const make = client ?? rawGenerators[language];
  const { setup, code } = make(shown, url, baseUrl.replace(/\/+$/, ''));
  const note = style === 'client' && !client
    ? language === 'javascript'
      ? 'There is no JavaScript client yet, so this is raw fetch for Node.js 18 or later.'
      : 'curl is raw HTTP; choose another language for a client.'
    : undefined;
  return { language, style: client ? 'client' : 'raw', syntax: syntaxOf[language], setup, code, ...(note ? { note } : {}) };
}

/** The extension images are saved with. */
const extension = (request: ImageGenerationRequest) => (request.output_format === 'jpeg' ? 'jpg' : request.output_format ?? 'png');
/** JSON of the request, `indent` spaces deep, with U+2028 and U+2029 escaped
 * for JavaScript. */
const body = (request: ImageGenerationRequest, indent = 2) =>
  JSON.stringify(request, null, indent).replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029');

const rawGenerators: Record<Language, ImageGenerator> = {
  curl: (request, url) => ({
    setup: 'Needs curl, jq, base64 and uuidgen. Set GATEWAY_API_KEY to an API key with the Inference scope.',
    code: [
      `curl ${shellQuoted(url)} \\`,
      '  -H "Authorization: Bearer $GATEWAY_API_KEY" \\',
      '  -H "Content-Type: application/json" \\',
      '  -H "Idempotency-Key: $(uuidgen)" \\',
      `  -d ${shellQuoted(body(request))} \\`,
      '  > response.json',
      `jq -r '.data[0].b64_json' response.json | base64 -d > image-1.${extension(request)}`,
      "jq '.usage' response.json",
    ].join('\n'),
  }),
  python: (request, url) => ({
    setup: 'Standard library only (Python 3.8+).',
    code: [
      'import base64',
      'import json',
      'import os',
      'import urllib.request',
      'import uuid',
      '',
      `body = ${body(request, 4)}`,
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
      '    answer = json.load(response)',
      'for number, image in enumerate(answer["data"], 1):',
      `    with open(f"image-{number}.${extension(request)}", "wb") as file:`,
      '        file.write(base64.b64decode(image["b64_json"]))',
      '    if image.get("revised_prompt"):',
      '        print(number, image["revised_prompt"])',
      'print("usage:", answer.get("usage"))',
    ].join('\n'),
  }),
  javascript: (request, url) => ({
    setup: 'Node.js 18 or later, no dependencies: save as images.mjs and run GATEWAY_API_KEY=… node images.mjs.',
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
      `  body: JSON.stringify(${body(request).replace(/\n/g, '\n  ')}),`,
      '});',
      'if (!response.ok) throw new Error(`${response.status}: ${await response.text()}`);',
      'const answer = await response.json();',
      'for (const [index, image] of answer.data.entries()) {',
      `  await writeFile(\`image-\${index + 1}.${extension(request)}\`, Buffer.from(image.b64_json, "base64"));`,
      '  if (image.revised_prompt) console.log(index + 1, image.revised_prompt);',
      '}',
      'console.log("usage:", answer.usage);',
    ].join('\n'),
  }),
  rust: (request, url) => ({
    setup: '# Cargo.toml\n[dependencies]\nreqwest = { version = "0.12", default-features = false, features = ["blocking", "json", "rustls-tls"] }\nserde_json = "1"',
    code: [
      'use std::collections::hash_map::RandomState;',
      'use std::hash::{BuildHasher, Hasher};',
      'use std::time::{SystemTime, UNIX_EPOCH};',
      '',
      'fn main() -> Result<(), Box<dyn std::error::Error>> {',
      '    // Any string unique to this call; retries of it reuse it.',
      '    // RandomState is seeded from the operating system per process.',
      '    let random = RandomState::new().build_hasher().finish();',
      '    let idempotency_key = format!("{:016x}{:x}", random, SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos());',
      `    let body: serde_json::Value = serde_json::from_str(${rustString(JSON.stringify(request))})?;`,
      '    let response = reqwest::blocking::Client::new()',
      `        .post(${rustString(url)})`,
      '        .bearer_auth(std::env::var("GATEWAY_API_KEY")?)',
      '        .header("Idempotency-Key", idempotency_key)',
      '        .json(&body)',
      '        .send()?',
      '        .error_for_status()?;',
      '    let answer: serde_json::Value = response.json()?;',
      '    let images = answer["data"].as_array().cloned().unwrap_or_default();',
      '    for (index, image) in images.iter().enumerate() {',
      '        let data = decode_base64(image["b64_json"].as_str().unwrap_or_default());',
      `        std::fs::write(format!("image-{}.${extension(request)}", index + 1), data)?;`,
      '        if let Some(revised) = image["revised_prompt"].as_str() {',
      '            println!("{} {}", index + 1, revised);',
      '        }',
      '    }',
      '    println!("usage: {}", answer["usage"]);',
      '    Ok(())',
      '}',
      '',
      '/// Standard base64 decoded; padding and anything else is skipped.',
      'fn decode_base64(text: &str) -> Vec<u8> {',
      '    let value = |c: u8| match c {',
      "        b'A'..=b'Z' => Some(c - b'A'),",
      "        b'a'..=b'z' => Some(c - b'a' + 26),",
      "        b'0'..=b'9' => Some(c - b'0' + 52),",
      "        b'+' => Some(62),",
      "        b'/' => Some(63),",
      '        _ => None,',
      '    };',
      '    let (mut out, mut bits, mut count) = (Vec::new(), 0u32, 0);',
      '    for six in text.bytes().filter_map(value) {',
      '        bits = (bits << 6) | u32::from(six);',
      '        count += 6;',
      '        if count >= 8 {',
      '            count -= 8;',
      '            out.push((bits >> count) as u8);',
      '        }',
      '    }',
      '    out',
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
      '\t"encoding/base64"',
      '\t"encoding/hex"',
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
      '\tif err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      '\tkey := make([]byte, 16)',
      '\tif _, err := rand.Read(key); err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      '\treq.Header.Set("Authorization", "Bearer "+os.Getenv("GATEWAY_API_KEY"))',
      '\treq.Header.Set("Content-Type", "application/json")',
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
      '\tvar answer struct {',
      '\t\tData []struct {',
      '\t\t\tB64JSON       string `json:"b64_json"`',
      '\t\t\tRevisedPrompt string `json:"revised_prompt"`',
      '\t\t} `json:"data"`',
      '\t\tUsage map[string]any `json:"usage"`',
      '\t}',
      '\tif err := json.NewDecoder(resp.Body).Decode(&answer); err != nil {',
      '\t\tlog.Fatal(err)',
      '\t}',
      '\tfor index, image := range answer.Data {',
      '\t\tdata, err := base64.StdEncoding.DecodeString(image.B64JSON)',
      '\t\tif err != nil {',
      '\t\t\tlog.Fatal(err)',
      '\t\t}',
      `\t\tif err := os.WriteFile(fmt.Sprintf("image-%d.${extension(request)}", index+1), data, 0o644); err != nil {`,
      '\t\t\tlog.Fatal(err)',
      '\t\t}',
      '\t\tif image.RevisedPrompt != "" {',
      '\t\t\tfmt.Println(index+1, image.RevisedPrompt)',
      '\t\t}',
      '\t}',
      '\tfmt.Println("usage:", answer.Usage)',
      '}',
    ].join('\n'),
  }),
  java: (request, url) => ({
    setup: 'JDK 17+ only (java.net.http). It saves the response as response.json: each data[].b64_json is a base64 image; parse it with the JSON library you use.',
    code: [
      'import java.net.URI;',
      'import java.net.http.HttpClient;',
      'import java.net.http.HttpRequest;',
      'import java.net.http.HttpResponse;',
      'import java.nio.file.Path;',
      'import java.util.UUID;',
      '',
      'public class Images {',
      '    public static void main(String[] args) throws Exception {',
      `        String body = ${javaString(JSON.stringify(request))};`,
      '        HttpRequest request = HttpRequest.newBuilder()',
      `                .uri(URI.create(${javaString(url)}))`,
      '                .header("Authorization", "Bearer " + System.getenv("GATEWAY_API_KEY"))',
      '                .header("Content-Type", "application/json")',
      '                .header("Idempotency-Key", UUID.randomUUID().toString())',
      '                .POST(HttpRequest.BodyPublishers.ofString(body))',
      '                .build();',
      '        HttpClient http = HttpClient.newHttpClient();',
      '        HttpResponse<Path> response = http.send(request, HttpResponse.BodyHandlers.ofFile(Path.of("response.json")));',
      '        System.out.println(response.statusCode() + " " + response.body());',
      '    }',
      '}',
    ].join('\n'),
  }),
  cpp: (request, url) => ({
    setup: 'C with libcurl: cc images.c $(pkg-config --cflags --libs libcurl). It saves the response as response.json: each data[].b64_json is a base64 image; parse it with the JSON library you use.',
    code: [
      '#include <curl/curl.h>',
      '#include <stdio.h>',
      '#include <stdlib.h>',
      '#include <string.h>',
      '',
      'int main(void) {',
      '    const char *api_key = getenv("GATEWAY_API_KEY");',
      '    if (!api_key) {',
      '        fputs("set GATEWAY_API_KEY\\n", stderr);',
      '        return 2;',
      '    }',
      `    const char *body = ${cString(JSON.stringify(request))};`,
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
      '    FILE *out = fopen("response.json", "wb");',
      '    if (!out) {',
      '        fputs("cannot write response.json\\n", stderr);',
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
