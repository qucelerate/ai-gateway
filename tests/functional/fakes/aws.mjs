// Fake AWS for the functional suite: STS AssumeRole, the Bedrock control
// plane's model listings, Bedrock Runtime's Converse and ConverseStream, and
// an S3 bucket in memory for the trace store (path-style, under /s3/). It shares the
// gateway container's network, so the gateway reaches it on loopback (the
// only plain-HTTP endpoints it accepts). Signatures are not checked; what
// each request carried is recorded for the suite to assert on.
import { createServer } from 'node:http';
import { crc32 } from 'node:zlib';

const PORT = Number(process.env.FAKES_PORT ?? 4599);
const ASSUMED_KEY = 'ASIAFUNCTIONALTEST01';

export const FOUNDATION_MODELS = [
  { modelId: 'anthropic.claude-3-5-haiku-20241022-v1:0', modelName: 'Claude 3.5 Haiku' },
  { modelId: 'amazon.nova-micro-v1:0', modelName: 'Nova Micro' },
];
export const INFERENCE_PROFILES = [
  { inferenceProfileId: 'us.anthropic.claude-3-5-haiku-20241022-v1:0', inferenceProfileName: 'US Claude 3.5 Haiku' },
];

let requests = [];
/** The trace store's objects, by path (`/s3/<bucket>/<name>`). */
const objects = new Map();

// The README's recording (specs/readme-media.spec.ts) plays a support app:
// its requests open with this system prompt. Those get an answer that fits
// the ticket and usage counted from the text (about four characters a
// token), so their cost is what such traffic costs; every other request
// keeps the fixed answer and usage the other specs assert on. The spec
// repeats this opening.
const SUPPORT_APP = 'You are the support assistant for Acme Outfitters';
const REPLIES = [
  [/charged twice|duplicate charge/i, name => `Hi ${name},\n\nThanks for flagging this, and sorry for the trouble. I can see two identical charges on your order; I've refunded the duplicate, and it should be back on your card within 5 business days. You don't need to do anything else.\n\nBest,\nAcme Support`],
  [/address/i, name => `Hi ${name},\n\nGood news: your order hasn't been packed yet, so I've updated the delivery address to the one in your message. You'll get a new confirmation email within the hour.\n\nBest,\nAcme Support`],
  [/damaged|broken|cracked/i, name => `Hi ${name},\n\nI'm sorry it arrived damaged. I've sent a replacement by express shipping at no cost, and a prepaid return label for the damaged item is attached; please use it within 30 days.\n\nBest,\nAcme Support`],
  [/where is|tracking|hasn't arrived|late/i, name => `Hi ${name},\n\nYour parcel left our warehouse on Tuesday and the carrier's tracking shows it at your local depot; it's due tomorrow. If it hasn't arrived by Friday, reply here and I'll send a replacement.\n\nBest,\nAcme Support`],
  [/cancel/i, name => `Hi ${name},\n\nDone: your order is cancelled and the full amount has been refunded to your original payment method. It usually shows within 3 to 5 business days.\n\nBest,\nAcme Support`],
  [/size|exchange/i, name => `Hi ${name},\n\nHappy to swap it. I've reserved the size you asked for and emailed you a free return label; the new pair ships as soon as the carrier scans your return.\n\nBest,\nAcme Support`],
];
function supportAnswer(system, request) {
  if (!system.startsWith(SUPPORT_APP)) return null;
  const prompt = request.messages?.at(-1)?.content?.map(block => block.text ?? '').join('') ?? '';
  const name = /from ([A-Z][a-z]+)/.exec(prompt)?.[1] ?? 'there';
  const reply = REPLIES.find(([pattern]) => pattern.test(prompt))?.[1](name)
    ?? `Hi ${name},\n\nThanks for your message. I've passed it to the right team, and they'll get back to you within one business day.\n\nBest,\nAcme Support`;
  const sent = system.length + (request.messages ?? [])
    .flatMap(message => message.content ?? []).reduce((total, block) => total + (block.text?.length ?? 0), 0);
  const inputTokens = Math.ceil(sent / 4);
  const outputTokens = Math.ceil(reply.length / 4);
  return { text: reply, usage: { inputTokens, outputTokens, totalTokens: inputTokens + outputTokens } };
}

function send(response, status, type, body, headers = {}) {
  response.writeHead(status, { 'content-type': type, ...headers });
  response.end(body);
}

/** The access key a SigV4 Authorization header was signed with. */
function signedWith(header) {
  return /Credential=([^/]+)\//.exec(header ?? '')?.[1] ?? null;
}

function assumeRole(response, form) {
  if (form.get('Action') !== 'AssumeRole') return send(response, 400, 'text/xml', '<Error><Code>InvalidAction</Code></Error>');
  const expiration = new Date(Date.now() + 3_600_000).toISOString();
  send(response, 200, 'text/xml', `<AssumeRoleResponse><AssumeRoleResult><Credentials>
<AccessKeyId>${ASSUMED_KEY}</AccessKeyId><SecretAccessKey>functional-secret</SecretAccessKey>
<SessionToken>functional-session</SessionToken><Expiration>${expiration}</Expiration>
</Credentials></AssumeRoleResult></AssumeRoleResponse>`);
}

function converse(response, model, body) {
  const request = JSON.parse(body);
  const prompt = request.messages?.at(-1)?.content?.map(block => block.text ?? '').join('') ?? '';
  const system = (request.system ?? []).map(block => block.text ?? '').join('');
  const support = supportAnswer(system, request);
  send(response, 200, 'application/json', JSON.stringify({
    output: { message: { role: 'assistant', content: [{ text: support?.text ?? `fake ${model} heard: ${prompt}` }] } },
    stopReason: 'end_turn',
    usage: support?.usage ?? { inputTokens: 12, outputTokens: 7, totalTokens: 19 },
  }), { 'x-amzn-requestid': `fake-${requests.length}` });
}

/** One AWS event-stream message: a prelude, string headers, the payload and CRCs. */
function eventFrame(eventType, payload) {
  const headers = Buffer.concat(Object.entries({
    ':message-type': 'event',
    ':event-type': eventType,
    ':content-type': 'application/json',
  }).map(([name, value]) => {
    const nameBytes = Buffer.from(name);
    const valueBytes = Buffer.from(value);
    const length = Buffer.alloc(2);
    length.writeUInt16BE(valueBytes.length);
    return Buffer.concat([Buffer.from([nameBytes.length]), nameBytes, Buffer.from([7]), length, valueBytes]);
  }));
  const body = Buffer.from(JSON.stringify(payload));
  const prelude = Buffer.alloc(8);
  prelude.writeUInt32BE(12 + headers.length + body.length + 4, 0);
  prelude.writeUInt32BE(headers.length, 4);
  const preludeCrc = Buffer.alloc(4);
  preludeCrc.writeUInt32BE(crc32(prelude));
  const message = Buffer.concat([prelude, preludeCrc, headers, body]);
  const messageCrc = Buffer.alloc(4);
  messageCrc.writeUInt32BE(crc32(message));
  return Buffer.concat([message, messageCrc]);
}

/**
 * ConverseStream: the same answer as converse, a word per delta. A request
 * that offers tools and has no tool result yet is answered with a call to
 * the first tool, its input in fragments; once a result comes back, the
 * answer repeats it (specs/openai-sdk.spec.ts).
 */
function converseStream(response, model, body) {
  const request = JSON.parse(body);
  const last = request.messages?.at(-1)?.content ?? [];
  const result = last.find(block => block.toolResult)?.toolResult;
  const tool = request.toolConfig?.tools?.[0]?.toolSpec?.name;
  const prompt = result
    ? `tool result ${result.content?.map(block => block.text ?? JSON.stringify(block.json)).join('')}`
    : last.map(block => block.text ?? '').join('');
  response.writeHead(200, { 'content-type': 'application/vnd.amazon.eventstream', 'x-amzn-requestid': `fake-${requests.length}` });
  response.write(eventFrame('messageStart', { role: 'assistant' }));
  if (tool && !result) {
    response.write(eventFrame('contentBlockStart', { contentBlockIndex: 0, start: { toolUse: { toolUseId: 'tooluse_fake1', name: tool } } }));
    for (const input of ['{"city":', '"Paris"}']) {
      response.write(eventFrame('contentBlockDelta', { contentBlockIndex: 0, delta: { toolUse: { input } } }));
    }
    response.write(eventFrame('contentBlockStop', { contentBlockIndex: 0 }));
    response.write(eventFrame('messageStop', { stopReason: 'tool_use' }));
    return response.end(eventFrame('metadata', { usage: { inputTokens: 12, outputTokens: 7, totalTokens: 19 }, metrics: { latencyMs: 1 } }));
  }
  const words = `fake ${model} heard: ${prompt}`.split(/(?<= )/);
  for (const text of words) {
    response.write(eventFrame('contentBlockDelta', { contentBlockIndex: 0, delta: { text } }));
  }
  response.write(eventFrame('contentBlockStop', { contentBlockIndex: 0 }));
  response.write(eventFrame('messageStop', { stopReason: 'end_turn' }));
  response.end(eventFrame('metadata', { usage: { inputTokens: 12, outputTokens: 7, totalTokens: 19 }, metrics: { latencyMs: 1 } }));
}

const server = createServer((request, response) => {
  const chunks = [];
  request.on('data', chunk => chunks.push(chunk));
  request.on('end', () => {
    const raw = Buffer.concat(chunks);
    const body = raw.toString('utf8');
    const url = new URL(request.url ?? '/', 'http://fakes');
    const path = decodeURIComponent(url.pathname);
    if (path === '/__requests') return send(response, 200, 'application/json', JSON.stringify(requests));
    if (path === '/__reset' && request.method === 'POST') {
      requests = [];
      return send(response, 204, 'text/plain', '');
    }
    const record = { method: request.method, path, signedWith: signedWith(request.headers.authorization) };
    requests.push(record);
    if (path === '/sts/' && request.method === 'POST') {
      const form = new URLSearchParams(body);
      Object.assign(record, { roleArn: form.get('RoleArn'), externalId: form.get('ExternalId') });
      return assumeRole(response, form);
    }
    if (path === '/control/foundation-models') {
      return send(response, 200, 'application/json', JSON.stringify({ modelSummaries: FOUNDATION_MODELS }));
    }
    if (path === '/control/inference-profiles') {
      return send(response, 200, 'application/json', JSON.stringify({ inferenceProfileSummaries: INFERENCE_PROFILES }));
    }
    if (path.startsWith('/s3/')) {
      if (request.method === 'PUT') {
        objects.set(path, raw);
        return send(response, 200, 'application/xml', '');
      }
      if (request.method === 'GET') {
        const object = objects.get(path);
        return object
          ? send(response, 200, 'application/octet-stream', object)
          : send(response, 404, 'application/xml', '<Error><Code>NoSuchKey</Code></Error>');
      }
      if (request.method === 'DELETE') {
        objects.delete(path);
        return send(response, 204, 'application/xml', '');
      }
    }
    const runtime = /^\/runtime\/model\/(.+)\/(converse|converse-stream)$/.exec(path);
    if (runtime && request.method === 'POST') {
      record.model = runtime[1];
      record.stream = runtime[2] === 'converse-stream';
      return (record.stream ? converseStream : converse)(response, runtime[1], body);
    }
    send(response, 404, 'application/json', JSON.stringify({ message: `fake AWS has no ${request.method} ${path}` }));
  });
});

// Every interface, so the port the suite reads requests from can be
// published; the gateway itself calls 127.0.0.1.
server.listen(PORT, '0.0.0.0', () => console.log(`fake AWS on port ${PORT}`));
