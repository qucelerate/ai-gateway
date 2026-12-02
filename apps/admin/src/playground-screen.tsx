import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Button as CarbonButton } from '@carbon/react';
import {
  Attachment, ChevronDown, ChevronUp, Close, Code, Compare, Renew, SendFilled, StopFilled, View, ViewOff,
} from '@carbon/icons-react';
import { allPages, api, type ApiProblem, type CatalogDeployment, type CatalogPrice, type CatalogRoute, type ServiceAccount } from './api';
import { audioPricesText } from './audio-prices';
import { HighlightedCode } from './code-highlight';
import { toProblem } from './local-accounts';
import { formatMoney } from './money';
import { estimateCost, InferenceError, sendChat, type PlaygroundResult, type Usage } from './playground-api';
import { storedKey, storeKey, type HeldKey } from './playground-key-store';
import { MAX_AUDIO_CLIPS, attachAudio, audioBodyBytes, clipCount, looksLikeAudio } from './playground-audio';
import {
  MAX_SPEECH_INPUT, MAX_TRANSCRIPTION_BYTES, SPEECH_PATH, TRANSCRIPTIONS_PATH, audioModels, defaultVoice, hasAudioClient, sendSpeech,
  sendTranscription, sniffTranscriptionFormat, speechFileName, speechFormats, speechRequest, speechSnippet, transcriptionRequest,
  transcriptionSnippet,
  type AudioModel, type SpeechForm, type SpeechRequest, type TranscriptionFormat, type TranscriptionForm, type TranscriptionRequest,
} from './playground-audio-modes';
import {
  EMBEDDINGS_PATH, MAX_EMBEDDING_INPUTS, cosine, embeddingInputs, embeddingLanguages, embeddingModels, embeddingSnippet, sendEmbeddings,
  type EmbeddingModel, type EmbeddingResult,
} from './playground-embeddings';
import {
  IMAGES_PATH, MAX_IMAGES_PER_REQUEST, MAX_IMAGE_PROMPT, hasImageClient, imageFileName, imageFormats, imageGenerationCost, imageGenerationRequest,
  imageGenerationSnippet, imageModels, sendImageGeneration,
  type ImageGenerationForm, type ImageGenerationModel, type ImageGenerationRequest, type ImageGenerationResult,
} from './playground-image-generation';
import {
  CHAT_PATH, STREAM_PATH, hasClient, languages, snippet,
  type ChatAudio, type ChatImage, type ChatMessage, type CodeStyle, type Language, type PlaygroundRequest, type PlaygroundTool, type ToolCall, type ToolChoice,
} from './playground-code';
import {
  CLIENT_SECRETS_PATH, RealtimeSession, SECRET_SECONDS, TRANSCRIPTION_MODEL, browserDeps, emptySnapshot, realtimeModels, realtimeVoices, sessionTotals,
  type RealtimeDeps, type RealtimeModel, type VoiceSettings, type VoiceSnapshot,
} from './playground-realtime';
import { clientSecretSnippet, connectKinds, connectSnippet, hasRealtimeClient, type ConnectKind } from './playground-realtime-code';
import { sessionLength } from './realtime-limits';
import { DEFAULT_BODY_LIMIT, MAX_IMAGES, attachImages, formatBytes, imageCount, imagesBodyBytes } from './playground-images';
import { ReportError, SessionExpired, type SignIn } from './screen-feedback';
import { emptyView, writeView } from './table-view';
import {
  AppLink, Button, CheckOption, CopyButton, Dialog, EmptyState, FormField, InlineError, Message, NoCatalog, RadioOption, Select, TextArea, TextInput,
  formatDate,
} from './ui';
import { readDashboard, writeDashboard } from './usage-dashboard';

/** A chat alias the organization routes, with what it costs and allows. */
export type PlaygroundModel = {
  alias: string;
  model: string;
  deploymentName: string;
  /** Where the preferred deployment runs, when the catalog says. */
  location: string | null;
  /** How many deployments the alias routes to (D-023). */
  deployments: number;
  price: CatalogPrice | null;
  maxOutputTokens: number | null;
  /** Whether every deployment of the alias takes tools (D-032, D-023). */
  tools: boolean;
  /** Whether every deployment of the alias reads images in chat (D-036). */
  images: boolean;
  /** Whether every deployment of the alias hears audio clips in chat (D-038). */
  audio: boolean;
};

type Load =
  | { state: 'loading' }
  | { state: 'failed'; problem: ApiProblem }
  | {
    state: 'ready';
    models: PlaygroundModel[];
    embeddings: EmbeddingModel[];
    images: ImageGenerationModel[];
    transcription: AudioModel[];
    speech: AudioModel[];
    realtime: RealtimeModel[];
  };

/** What the primary alias is used for: an alias can route several
 * operations, and the picker lists it under each. */
type Mode = 'chat' | 'embeddings' | 'images' | 'transcription' | 'speech' | 'realtime';

/** An embeddings reply, with the inputs it embedded and the price of the alias. */
type EmbeddingRun = EmbeddingResult & { alias: string; inputs: string[]; price: CatalogPrice | null };
/** An image generation reply, with what was asked and what it cost. */
type ImageRun = ImageGenerationResult & { alias: string; prompt: string; cost: number | null; currency: string | null };

/** A reply with what it cost: the price of the alias it was sent to. */
type Reply = PlaygroundResult & { alias: string; price: CatalogPrice | null };
/** One turn of a conversation; an assistant turn the page received keeps
 * its reply's facts. */
type Entry = ChatMessage & { reply?: Reply };
/** One conversation with one alias. Comparing runs two or three. */
type Lane = {
  id: number;
  alias: string;
  entries: Entry[];
  /** The user message on its way, shown until its reply arrives. */
  pending: string | null;
  /** The images the message on its way carries. */
  pendingImages: ChatImage[];
  /** Its audio clips. */
  pendingAudio: ChatAudio[];
  partial: string;
  /** The tool calls of the reply on its way, as they stream. */
  partialCalls: ToolCall[];
  failure: InferenceError | null;
  /** The message a failed request carried, to retry it. */
  failedPrompt: string | null;
  /** The images it carried. */
  failedImages: ChatImage[];
  /** Its audio clips. */
  failedAudio: ChatAudio[];
  sending: boolean;
};

const MAX_TOKENS_LIMIT = 4096;
const TEMPORARY_KEY_MS = 60 * 60 * 1000;
const MAX_LANES = 3;

/** The service account a person's temporary playground keys belong to. */
export function playgroundAccountName(userId: string): string {
  return `playground-${userId}`;
}

/** Chat aliases of a release, by alias, with their deployment's chat price.
 * An alias routed to several deployments (D-023) shows its preferred one
 * (lowest priority, then highest weight) and the tightest output cap of all
 * of them, which is the cap the gateway applies. */
export function playgroundModels(routes: CatalogRoute[], deployments: CatalogDeployment[]): PlaygroundModel[] {
  const byId = new Map(deployments.map(deployment => [deployment.id, deployment]));
  const chatRoutes = routes.filter(route => route.operation === 'chat');
  const models = new Map<string, PlaygroundModel & { rank: [number, number]; ids: Set<string> }>();
  for (const route of routes) {
    if (route.operation !== 'chat' && route.operation !== 'chat_stream') continue;
    // A `chat_stream` route of a release stored before D-020 counts only
    // where the alias has no chat route.
    if (route.operation === 'chat_stream' && chatRoutes.some(other => other.alias === route.alias)) continue;
    // Streaming is priced and capped by the chat operation (D-020).
    const deployment = byId.get(route.deployment_id);
    const chat = deployment?.operations.find(operation => operation.operation === 'chat');
    const cap = chat?.capability?.max_output_tokens ?? null;
    const tools = chat?.capability?.tools === true;
    const images = chat?.capability?.images === true;
    const audio = chat?.capability?.audio_input === true;
    const rank: [number, number] = [route.priority ?? 1, -(route.weight ?? 1)];
    const existing = models.get(route.alias);
    const tighter = (a: number | null, b: number | null) => (a === null ? b : b === null ? a : Math.min(a, b));
    if (existing) {
      existing.maxOutputTokens = tighter(existing.maxOutputTokens, cap);
      // An alias takes tools, images or audio only if every deployment it routes to does.
      existing.tools &&= tools;
      existing.images &&= images;
      existing.audio &&= audio;
      existing.ids.add(route.deployment_id);
      existing.deployments = existing.ids.size;
      const better = rank[0] < existing.rank[0] || (rank[0] === existing.rank[0] && rank[1] < existing.rank[1]);
      if (!better) continue;
      models.set(route.alias, {
        ...existing, model: route.model, deploymentName: route.deployment_name, location: deployment?.location ?? null, price: chat?.price ?? null, rank,
      });
      continue;
    }
    models.set(route.alias, {
      alias: route.alias,
      model: route.model,
      deploymentName: route.deployment_name,
      location: deployment?.location ?? null,
      deployments: 1,
      price: chat?.price ?? null,
      maxOutputTokens: cap,
      tools,
      images,
      audio,
      rank,
      ids: new Set([route.deployment_id]),
    });
  }
  return [...models.values()]
    .map(({ rank: _rank, ids: _ids, ...model }) => model)
    .sort((a, b) => a.alias.localeCompare(b.alias));
}

export type Form = {
  alias: string;
  /** The instructions: the system prompt. */
  system: string;
  /** The conversation so far. */
  messages: ChatMessage[];
  /** What the composer holds: the next user message. */
  draft: string;
  /** The images attached to it (D-036). */
  images?: ChatImage[];
  /** The audio clips attached to it (D-038). */
  audio?: ChatAudio[];
  maxTokens: string;
  temperature: string;
  /** The tools the model may call, as the Tools section holds them. */
  tools?: ToolDraft[];
  /** `auto`, `none`, `required`, or `function:` and a tool's name. */
  toolChoice?: string;
  /** Whether a reply may make several calls. */
  parallel?: boolean;
  /** Sends the conversation as it is, after tool results: no new message. */
  continuing?: boolean;
};

/** A tool as the Tools section holds it: its parameters as JSON text. */
export type ToolDraft = { key: number; name: string; description: string; parameters: string };

type FormErrors = Partial<Record<'maxTokens' | 'temperature' | 'messages' | 'alias' | 'tools', string>>;

const TOOL_NAME = /^[A-Za-z_][A-Za-z0-9_-]{0,63}$/;
const MAX_TOOLS = 128;

/** The tools a form defines, or why one is wrong. */
export function buildTools(drafts: ToolDraft[]): { tools: PlaygroundTool[]; problem: string | null; problems: Map<number, string> } {
  const problems = new Map<number, string>();
  const tools: PlaygroundTool[] = [];
  const seen = new Set<string>();
  for (const draft of drafts) {
    const name = draft.name.trim();
    if (!TOOL_NAME.test(name)) {
      problems.set(draft.key, 'A name of up to 64 letters, digits, _ and -, not starting with a digit or -.');
      continue;
    }
    if (seen.has(name)) {
      problems.set(draft.key, `Another tool is named ${name}.`);
      continue;
    }
    seen.add(name);
    let parameters: Record<string, unknown> | undefined;
    if (draft.parameters.trim()) {
      let parsed: unknown;
      try {
        parsed = JSON.parse(draft.parameters);
      } catch {
        problems.set(draft.key, 'The parameters are not valid JSON.');
        continue;
      }
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed) || (parsed as { type?: unknown }).type !== 'object') {
        problems.set(draft.key, 'The parameters are a JSON Schema whose "type" is "object".');
        continue;
      }
      parameters = parsed as Record<string, unknown>;
    }
    tools.push({
      type: 'function',
      function: { name, ...(draft.description.trim() ? { description: draft.description } : {}), ...(parameters ? { parameters } : {}) },
    });
  }
  const problem = problems.size > 0
    ? `${problems.size === 1 ? 'A tool needs' : `${problems.size} tools need`} fixing.`
    : drafts.length > MAX_TOOLS ? `A request holds at most ${MAX_TOOLS} tools.` : null;
  return { tools, problem, problems };
}

/** The calls of `messages` no tool message answers yet. */
export function unansweredCalls(messages: ChatMessage[]): ToolCall[] {
  let last = messages.length - 1;
  while (last >= 0 && !(messages[last].role === 'assistant' && messages[last].tool_calls?.length)) last -= 1;
  if (last < 0) return [];
  const later = messages.slice(last + 1);
  if (later.some(message => message.role !== 'tool')) return [];
  const answered = new Set(later.map(message => message.tool_call_id));
  return messages[last].tool_calls!.filter(call => !answered.has(call.id));
}

/** The request the form describes (the conversation, then the composer's
 * message), or what is wrong with it. */
export function buildRequest(form: Form, model: PlaygroundModel | undefined): { request: PlaygroundRequest; errors: FormErrors } {
  const errors: FormErrors = {};
  if (!form.alias) errors.alias = 'Choose a model.';
  const messages: ChatMessage[] = [
    ...(form.system.trim() ? [{ role: 'system' as const, content: form.system }] : []),
    ...form.messages.map(({ role, content, tool_calls, tool_call_id, images, audio }) => ({
      role,
      content,
      ...(tool_calls?.length ? { tool_calls } : {}),
      ...(tool_call_id !== undefined ? { tool_call_id } : {}),
      ...(images?.length ? { images } : {}),
      ...(audio?.length ? { audio } : {}),
    })),
    ...(!form.continuing && (form.draft.trim() || form.images?.length || form.audio?.length)
      ? [{ role: 'user' as const, content: form.draft, ...(form.images?.length ? { images: form.images } : {}), ...(form.audio?.length ? { audio: form.audio } : {}) }]
      : []),
  ];
  const awaiting = unansweredCalls(form.messages).length > 0;
  if (form.continuing) {
    if (awaiting) errors.messages = 'Enter the result of every tool call.';
  } else if (awaiting) {
    errors.messages = 'Enter the tool calls’ results first, or start a new chat.';
  } else if (!form.draft.trim() && !form.images?.length && !form.audio?.length) {
    errors.messages = 'Write a message.';
  }
  if (messages.length > 128) errors.messages = 'A request holds at most 128 messages. Start a new chat.';
  if (imageCount(messages) > MAX_IMAGES) errors.messages = `A request carries at most ${MAX_IMAGES} images, the conversation’s included. Remove some, or start a new chat.`;
  if (clipCount(messages) > MAX_AUDIO_CLIPS) errors.messages = `A request carries at most ${MAX_AUDIO_CLIPS} audio clips, the conversation’s included. Remove some, or start a new chat.`;
  const limit = Math.min(MAX_TOKENS_LIMIT, model?.maxOutputTokens ?? MAX_TOKENS_LIMIT);
  let maxTokens: number | undefined;
  if (form.maxTokens.trim()) {
    maxTokens = Number(form.maxTokens);
    if (!Number.isInteger(maxTokens) || maxTokens < 1 || maxTokens > limit) errors.maxTokens = `A whole number from 1 to ${limit}.`;
  }
  let temperature: number | undefined;
  if (form.temperature.trim()) {
    temperature = Number(form.temperature);
    if (!Number.isFinite(temperature) || temperature < 0 || temperature > 2) errors.temperature = 'A number from 0 to 2.';
  }
  const { tools, problem } = buildTools(form.tools ?? []);
  if (problem) errors.tools = problem;
  const calls = form.messages.some(message => message.role === 'tool' || message.tool_calls?.length);
  if (!problem && calls && tools.length === 0) errors.tools = 'The conversation has tool calls: define its tools, or start a new chat.';
  let toolChoice: ToolChoice | undefined;
  const choice = form.toolChoice ?? 'auto';
  if (tools.length > 0 && choice !== 'auto') {
    if (choice.startsWith('function:')) {
      const name = choice.slice('function:'.length);
      if (tools.some(tool => tool.function.name === name)) toolChoice = { type: 'function', function: { name } };
      else if (!errors.tools) errors.tools = `No tool is named ${name}; choose another tool choice.`;
    } else {
      toolChoice = choice as ToolChoice;
    }
  }
  return {
    request: {
      model: form.alias,
      messages,
      ...(maxTokens !== undefined && !errors.maxTokens ? { max_tokens: maxTokens } : {}),
      ...(temperature !== undefined && !errors.temperature ? { temperature } : {}),
      ...(tools.length > 0 ? { tools } : {}),
      ...(toolChoice !== undefined ? { tool_choice: toolChoice } : {}),
      ...(tools.length > 0 && form.parallel === false ? { parallel_tool_calls: false } : {}),
    },
    errors,
  };
}

/** The request a snippet shows: the conversation on screen, or an example
 * question while there is none, so the code always sends something. */
export function codeRequest(request: PlaygroundRequest): PlaygroundRequest {
  // Calls still waiting for their results get a placeholder for each, so
  // the code sends a conversation the gateway takes.
  const messages = request.messages.flatMap((message, index): ChatMessage[] => {
    if (message.role !== 'assistant' || !message.tool_calls?.length) return [message];
    const answered = new Set(request.messages.slice(index + 1).filter(later => later.role === 'tool').map(later => later.tool_call_id));
    const missing = message.tool_calls.filter(call => !answered.has(call.id));
    return [message, ...missing.map(call => ({ role: 'tool' as const, tool_call_id: call.id, content: `The result of ${call.function.name}.` }))];
  });
  const shown = messages.length === request.messages.length ? request : { ...request, messages };
  if (shown.messages.some(message => message.role === 'user' && (message.content.trim() || message.images?.length || message.audio?.length))) return shown;
  return { ...shown, messages: [...shown.messages, { role: 'user', content: 'What can you help me with?' }] };
}

let laneIds = 0;
const emptyLane = {
  entries: [], pending: null, pendingImages: [], pendingAudio: [], partial: '', partialCalls: [], failure: null, failedPrompt: null, failedImages: [], failedAudio: [], sending: false,
};
const newLane = (alias: string): Lane => ({ id: ++laneIds, alias, ...emptyLane });
const clearLane = (lane: Lane): Lane => ({ ...lane, ...emptyLane });
let toolKeys = 0;
const EXAMPLE_PARAMETERS = JSON.stringify({ type: 'object', properties: { city: { type: 'string', description: 'The city, such as Paris.' } }, required: ['city'] }, null, 2);

/**
 * Models → Playground (D-025, D-031): a workspace with a settings rail on the
 * left (the model, the key it calls with, the system prompt, parameters and
 * advanced options) and the conversation on the right, a composer under it
 * and each reply's tokens, cost, latency and trace beside it. *Continue in
 * code* shows the code that sends the same conversation; *Compare models* sends one prompt to two or three
 * aliases side by side. The admin session never reaches the inference API.
 */
export function PlaygroundScreen({ organizationId, userId, ...signIn }: SignIn & { organizationId: string; userId: string }) {
  const [load, setLoad] = useState<Load>({ state: 'loading' });
  const [lanes, setLanes] = useState<Lane[]>(() => [newLane('')]);
  const [mode, setMode] = useState<Mode>('chat');
  const [system, setSystem] = useState('');
  const [draft, setDraft] = useState('');
  /** Images attached to the composer's message (D-036). */
  const [attachments, setAttachments] = useState<ChatImage[]>([]);
  /** Audio clips attached to it (D-038). */
  const [clips, setClips] = useState<ChatAudio[]>([]);
  const [attachProblems, setAttachProblems] = useState<string[]>([]);
  const [maxTokens, setMaxTokens] = useState('256');
  const [temperature, setTemperature] = useState('');
  const [stream, setStream] = useState(true);
  const [tools, setTools] = useState<ToolDraft[]>([]);
  const [toolChoice, setToolChoice] = useState('auto');
  const [parallel, setParallel] = useState(true);
  const [touched, setTouched] = useState(false);
  // Kept for the tab: a reload keeps the key, closing the tab forgets it.
  const [key, setHeldKey] = useState<HeldKey | null>(() => storedKey(organizationId, userId));
  const keyRef = useRef(key);
  const setKey = (next: HeldKey | null) => {
    keyRef.current = next;
    setHeldKey(next);
    storeKey(organizationId, userId, next);
  };
  /** A temporary key being created for a send: a second send waits for it
   * rather than creating another. */
  const creatingKey = useRef<Promise<HeldKey | null> | null>(null);
  const [pasted, setPasted] = useState('');
  const [keyBusy, setKeyBusy] = useState(false);
  const [keyProblem, setKeyProblem] = useState<ApiProblem | null>(null);
  const [open, setOpen] = useState(() => ({ key: key === null, parameters: true, tools: false, advanced: false, instructions: true }));
  const [codeOpen, setCodeOpen] = useState(false);
  const [embedText, setEmbedText] = useState('');
  const [imageForm, setImageForm] = useState<Omit<ImageGenerationForm, 'alias'>>({ prompt: '', n: '1', option: -1, format: 'png' });
  const [transcribeForm, setTranscribeForm] = useState<Omit<TranscriptionForm, 'alias'>>({ language: '', prompt: '', temperature: '' });
  /** The clip to transcribe (D-038). */
  const [transcribeClip, setTranscribeClip] = useState<PickedClip | null>(null);
  // A clip replaced or left behind lets go of its object URL.
  useEffect(() => () => { if (transcribeClip) revokeUrl(transcribeClip.url); }, [transcribeClip]);
  /** The speech form; a blank voice is the model's family's default. */
  const [speechForm, setSpeechForm] = useState<Omit<SpeechForm, 'alias'>>({ input: '', voice: '', instructions: '', speed: '', format: 'mp3' });
  /** Voice mode's settings (D-039), applied when a session starts. */
  const [voiceForm, setVoiceForm] = useState<VoiceSettings & { mic: boolean }>({ voice: 'alloy', instructions: '', transcribe: true, mic: true });
  const abort = useRef<AbortController | null>(null);
  /** Bumped by *New chat*: replies of an earlier batch are dropped. */
  const generation = useRef(0);

  const loadModels = useCallback(async () => {
    setLoad({ state: 'loading' });
    try {
      const deployments = await allPages<CatalogDeployment, Awaited<ReturnType<typeof api.listDeployments>>>(token =>
        api.listDeployments(organizationId, { page_size: 100, page_token: token }));
      const releaseId = deployments.first.release_id;
      if (!releaseId) {
        setLoad({ state: 'ready', models: [], embeddings: [], images: [], transcription: [], speech: [], realtime: [] });
        return;
      }
      const routes = await allPages<CatalogRoute, Awaited<ReturnType<typeof api.listRoutes>>>(token =>
        api.listRoutes(organizationId, releaseId, { page_size: 100, page_token: token }));
      const models = playgroundModels(routes.items, deployments.items);
      const embeddings = embeddingModels(routes.items, deployments.items);
      const images = imageModels(routes.items, deployments.items);
      const transcription = audioModels(routes.items, deployments.items, 'transcription');
      const speech = audioModels(routes.items, deployments.items, 'speech');
      const realtime = realtimeModels(routes.items, deployments.items);
      setLoad({ state: 'ready', models, embeddings, images, transcription, speech, realtime });
      const known = (alias: string) => [...models, ...embeddings, ...images, ...transcription, ...speech, ...realtime].some(model => model.alias === alias);
      setLanes(current => current.map((lane, index) => (lane.alias && known(lane.alias)
        ? lane
        : {
            ...lane,
            alias: models[index]?.alias ?? models[0]?.alias ?? embeddings[0]?.alias ?? images[0]?.alias ?? transcription[0]?.alias ?? speech[0]?.alias ?? realtime[0]?.alias ?? '',
          })));
    } catch (caught) {
      setLoad({ state: 'failed', problem: toProblem(caught) });
    }
  }, [organizationId]);
  useEffect(() => { void loadModels(); }, [loadModels]);
  // Leaving the page stops replies still streaming, and sends still waiting
  // for their key.
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      abort.current?.abort();
    };
  }, []);

  const models = load.state === 'ready' ? load.models : [];
  const embeddings = load.state === 'ready' ? load.embeddings : [];
  const imageAliases = load.state === 'ready' ? load.images : [];
  const transcriptionAliases = load.state === 'ready' ? load.transcription : [];
  const speechAliases = load.state === 'ready' ? load.speech : [];
  const realtimeAliases = load.state === 'ready' ? load.realtime : [];
  const modelOf = (alias: string) => models.find(candidate => candidate.alias === alias);
  const primary = lanes[0];
  const model = modelOf(primary.alias);
  /** The embedding alias chosen, when the playground is in embeddings mode:
   * an alias routed only for embeddings, or one also routed for chat whose
   * embeddings entry was picked. */
  const embeddingModel = mode === 'embeddings' || (mode === 'chat' && !model) ? embeddings.find(candidate => candidate.alias === primary.alias) : undefined;
  /** The image generation alias chosen, in images mode, likewise. */
  const imageModel = !embeddingModel && (mode === 'images' || !model) ? imageAliases.find(candidate => candidate.alias === primary.alias) : undefined;
  const imageBuilt = imageGenerationRequest({ ...imageForm, alias: primary.alias }, imageModel);
  /** The transcription alias chosen, in transcribe mode, likewise (D-038). */
  const transcriptionModel = !embeddingModel && !imageModel && (mode === 'transcription' || !model)
    ? transcriptionAliases.find(candidate => candidate.alias === primary.alias)
    : undefined;
  /** The speech alias chosen, in speech mode, likewise. */
  const speechModel = !embeddingModel && !imageModel && !transcriptionModel && (mode === 'speech' || !model)
    ? speechAliases.find(candidate => candidate.alias === primary.alias)
    : undefined;
  /** The realtime alias chosen, in voice mode, likewise (D-039). */
  const realtimeModel = !embeddingModel && !imageModel && !transcriptionModel && !speechModel && (mode === 'realtime' || !model)
    ? realtimeAliases.find(candidate => candidate.alias === primary.alias)
    : undefined;
  const chatMode = !embeddingModel && !imageModel && !transcriptionModel && !speechModel && !realtimeModel;
  const transcribeBuilt = transcriptionRequest({ ...transcribeForm, alias: primary.alias }, transcribeClip);
  const speechBuilt = speechRequest({ ...speechForm, alias: primary.alias, voice: speechForm.voice.trim() || defaultVoice(speechModel?.family) });
  const sending = lanes.some(lane => lane.sending);
  const formFor = (lane: Lane): Form => ({ alias: lane.alias, system, messages: lane.entries, draft, images: attachments, audio: clips, maxTokens, temperature, tools, toolChoice, parallel });
  const built = lanes.map(lane => buildRequest(formFor(lane), modelOf(lane.alias)));
  const errors: FormErrors = Object.assign({}, ...built.map(entry => entry.errors).reverse());
  const valid = Object.keys(errors).length === 0;
  const shownErrors = touched ? errors : {};
  // The code sends what the conversation shows: the composer's message, or
  // else a message that failed and waits to be retried.
  const primaryRequest = draft.trim() || attachments.length || clips.length || primary.failedPrompt === null
    ? built[0].request
    : buildRequest({ ...formFor(primary), draft: primary.failedPrompt, images: primary.failedImages, audio: primary.failedAudio }, model).request;

  const updateLane = (id: number, change: (lane: Lane) => Lane) => setLanes(current => current.map(lane => (lane.id === id ? change(lane) : lane)));
  const toggle = (section: keyof typeof open, value?: boolean) => setOpen(current => ({ ...current, [section]: value ?? !current[section] }));

  /** Creates a temporary key and holds it; `null`, with the problem shown,
   * when it cannot. */
  const createTemporaryKey = async (): Promise<HeldKey | null> => {
    setKeyBusy(true);
    setKeyProblem(null);
    try {
      const name = playgroundAccountName(userId);
      const accounts = await allPages<ServiceAccount, Awaited<ReturnType<typeof api.listServiceAccounts>>>(token => api.listServiceAccounts(organizationId, { page_size: 100, page_token: token }));
      let account = accounts.items.find(candidate => candidate.name === name && candidate.owner_user_id === userId && candidate.enabled);
      if (!account) account = (await api.createServiceAccount(organizationId, name)).data;
      const created = (await api.createApiKey(organizationId, account.id, {
        scopes: ['Inference', 'Embeddings'],
        expires_at: new Date(Date.now() + TEMPORARY_KEY_MS).toISOString(),
      })).data;
      if (!created.secret) throw new Error('The new key’s secret was not returned.');
      const held: HeldKey = { source: 'temporary', secret: created.secret, key: created.metadata };
      if (!mounted.current) {
        // The page was left meanwhile: a later visit may hold another key
        // by now, so this one is revoked rather than kept over it.
        void api.revokeApiKey(organizationId, created.metadata.service_account_id, created.metadata.id, created.metadata.version).catch(() => {});
        return null;
      }
      setKey(held);
      toggle('key', false);
      return held;
    } catch (caught) {
      setKeyProblem(toProblem(caught));
      toggle('key', true);
      return null;
    } finally {
      setKeyBusy(false);
    }
  };
  /** The key to send with: the one held, or else a temporary one created
   * now, so trying a model needs no setup. */
  const keyForSending = async () => {
    if (keyRef.current) return keyRef.current;
    creatingKey.current ??= createTemporaryKey().finally(() => { creatingKey.current = null; });
    return creatingKey.current;
  };
  /** A chat send waiting for its key: another submit meanwhile is ignored. */
  const awaitingKey = useRef(false);
  /** The key for a send of the current chat: `null` when there is none, when
   * another send already waits, or when *New chat* or leaving the page
   * discarded the send while it waited. */
  const keyForThisChat = async () => {
    if (awaitingKey.current) return null;
    awaitingKey.current = true;
    const batch = generation.current;
    try {
      const held = await keyForSending();
      return held && mounted.current && generation.current === batch ? held : null;
    } finally {
      awaitingKey.current = false;
    }
  };

  const forgetKey = async () => {
    if (key?.source === 'temporary') {
      setKeyBusy(true);
      setKeyProblem(null);
      try {
        await api.revokeApiKey(organizationId, key.key.service_account_id, key.key.id, key.key.version);
      } catch (caught) {
        setKeyProblem(toProblem(caught));
        setKeyBusy(false);
        return;
      }
      setKeyBusy(false);
    }
    setKey(null);
  };

  /** Sends `text` after each target lane's conversation, each its own
   * request with its own idempotency key; `null` sends the conversation as
   * it is, to continue after tool results. A batch that *New chat*
   * discarded changes nothing when it finishes. */
  const run = async (
    text: string | null,
    targets: { lane: Lane; request: PlaygroundRequest; price: CatalogPrice | null }[],
    secret: string,
    images: ChatImage[] = [],
    audio: ChatAudio[] = [],
  ) => {
    const controller = new AbortController();
    abort.current = controller;
    const batch = generation.current;
    const live = () => generation.current === batch;
    const ids = new Set(targets.map(target => target.lane.id));
    setLanes(current => current.map(lane => (ids.has(lane.id)
      ? { ...lane, pending: text, pendingImages: images, pendingAudio: audio, partial: '', partialCalls: [], failure: null, failedPrompt: null, failedImages: [], failedAudio: [], sending: true }
      : lane)));
    let aborted = 0;
    await Promise.all(targets.map(async ({ lane, request, price }) => {
      try {
        const answer = await sendChat(secret, request, stream, {
          signal: controller.signal,
          onDelta: piece => { if (live()) updateLane(lane.id, current => ({ ...current, partial: current.partial + piece })); },
          onToolCalls: calls => { if (live()) updateLane(lane.id, current => ({ ...current, partialCalls: calls })); },
        });
        if (!live()) return;
        const reply: Entry = {
          role: 'assistant',
          content: answer.content,
          ...(answer.toolCalls.length ? { tool_calls: answer.toolCalls } : {}),
          reply: { ...answer, alias: request.model, price },
        };
        updateLane(lane.id, current => ({
          ...current,
          entries: [
            ...current.entries,
            ...(text === null ? [] : [{ role: 'user' as const, content: text, ...(images.length ? { images } : {}), ...(audio.length ? { audio } : {}) }]),
            reply,
          ],
          pending: null,
          pendingImages: [],
          pendingAudio: [],
          partial: '',
          partialCalls: [],
          sending: false,
        }));
      } catch (caught) {
        const stopped = caught instanceof DOMException && caught.name === 'AbortError';
        if (stopped) aborted += 1;
        if (!live()) return;
        const failure = caught instanceof InferenceError
          ? caught
          : stopped
            ? null
            : new InferenceError(0, 'request_failed', caught instanceof Error ? caught.message : 'The request failed.', null);
        // A failed lane keeps its message, to retry that lane alone.
        updateLane(lane.id, current => ({
          ...current,
          pending: null,
          pendingImages: [],
          pendingAudio: [],
          partial: '',
          partialCalls: [],
          failure,
          failedPrompt: stopped ? null : text,
          failedImages: stopped ? [] : images,
          failedAudio: stopped ? [] : audio,
          sending: false,
        }));
      }
    }));
    // A later batch may have started meanwhile; its controller stays.
    if (abort.current === controller) abort.current = null;
    // Stopped before anything answered: the message goes back to the composer.
    if (text !== null && live() && aborted === targets.length) restoreDraft(text, images, audio);
  };

  /** Puts a message that did not go back in the composer, unless something
   * new was written or attached meanwhile. */
  const restoreDraft = (text: string, images: ChatImage[], audio: ChatAudio[]) => {
    setDraft(current => current || text);
    setAttachments(current => (current.length ? current : images));
    setClips(current => (current.length ? current : audio));
  };

  /** Sends the composer's message to every lane at once. */
  const send = async () => {
    setTouched(true);
    // A setting that blocks the send is shown, not left in a closed section.
    if (errors.maxTokens || errors.temperature) toggle('parameters', true);
    if (errors.tools) toggle('tools', true);
    if (!valid || sending || awaitingKey.current) return;
    const text = draft;
    const images = attachments;
    const audio = clips;
    const targets = lanes.map((lane, index) => ({ lane, request: built[index].request, price: modelOf(lane.alias)?.price ?? null }));
    // The composer clears at once, so what is typed while the key is made
    // is the next message, not lost when this one goes.
    setDraft('');
    setAttachments([]);
    setClips([]);
    setAttachProblems([]);
    setTouched(false);
    const batch = generation.current;
    const held = await keyForThisChat();
    if (!held) {
      // Not sent, and the chat still open: the message goes back, unless
      // something new was typed.
      if (mounted.current && generation.current === batch) restoreDraft(text, images, audio);
      return;
    }
    await run(text, targets, held.secret, images, audio);
  };

  /** Attaches image and audio files (WAV, MP3) to the composer's message,
   * each checked. Files are read while the composer may change: what was
   * removed meanwhile stays removed, another attach's files are kept, and a
   * read for a chat since cleared is dropped. */
  const attach = async (files: File[]) => {
    if (files.length === 0) return;
    const batch = generation.current;
    const alreadyImages = Math.max(0, ...lanes.map(lane => imageCount(lane.entries)));
    const alreadyClips = Math.max(0, ...lanes.map(lane => clipCount(lane.entries)));
    // The limits are said against what is attached now; the merges below
    // keep to them whatever changed while the files were read.
    const [{ images: read, problems }, { audio: heard, problems: audioProblems }] = await Promise.all([
      attachImages(files.filter(file => !looksLikeAudio(file)), [], alreadyImages + attachments.length),
      attachAudio(files.filter(looksLikeAudio), [], alreadyClips + clips.length),
    ]);
    if (!mounted.current || generation.current !== batch) return;
    setAttachments(current => [...current, ...read.slice(0, Math.max(0, MAX_IMAGES - alreadyImages - current.length))]);
    setClips(current => [...current, ...heard.slice(0, Math.max(0, MAX_AUDIO_CLIPS - alreadyClips - current.length))]);
    setAttachProblems([...problems, ...audioProblems]);
  };

  /** Sends a failed lane's message again, to that lane only. */
  const retry = async (lane: Lane) => {
    if (sending || lane.failedPrompt === null) return;
    const { request, errors: retryErrors } = buildRequest({ ...formFor(lane), draft: lane.failedPrompt, images: lane.failedImages, audio: lane.failedAudio }, modelOf(lane.alias));
    // Settings changed since to something invalid: show why, send nothing.
    if (retryErrors.maxTokens || retryErrors.temperature || retryErrors.alias) {
      setTouched(true);
      toggle('parameters', true);
      return;
    }
    const held = await keyForThisChat();
    if (!held) return;
    await run(lane.failedPrompt, [{ lane, request, price: modelOf(lane.alias)?.price ?? null }], held.secret, lane.failedImages, lane.failedAudio);
  };

  /** Answers a lane's tool calls with `results` (by call id), then sends
   * the conversation on, to that lane only. */
  const continueWith = async (lane: Lane, results: Map<string, string>) => {
    if (sending) return;
    const calls = unansweredCalls(lane.entries);
    const answers: Entry[] = calls.map(call => ({ role: 'tool', tool_call_id: call.id, content: results.get(call.id) ?? '' }));
    const entries = [...lane.entries, ...answers];
    const { request, errors: continueErrors } = buildRequest({ ...formFor(lane), messages: entries, continuing: true }, modelOf(lane.alias));
    if (Object.keys(continueErrors).length > 0) {
      setTouched(true);
      if (continueErrors.maxTokens || continueErrors.temperature) toggle('parameters', true);
      if (continueErrors.tools) toggle('tools', true);
      return;
    }
    // The results join the conversation at once: a failed send keeps them,
    // to continue again.
    updateLane(lane.id, current => ({ ...current, entries, failure: null, failedPrompt: null }));
    const held = await keyForThisChat();
    if (!held) return;
    await run(null, [{ lane: { ...lane, entries }, request, price: modelOf(lane.alias)?.price ?? null }], held.secret);
  };

  /** Sends a lane's conversation on after tool results that did not go. */
  const resume = async (lane: Lane) => {
    if (sending) return;
    const { request, errors: resumeErrors } = buildRequest({ ...formFor(lane), continuing: true }, modelOf(lane.alias));
    if (Object.keys(resumeErrors).length > 0) {
      setTouched(true);
      if (resumeErrors.tools) toggle('tools', true);
      if (resumeErrors.maxTokens || resumeErrors.temperature) toggle('parameters', true);
      return;
    }
    const held = await keyForThisChat();
    if (!held) return;
    await run(null, [{ lane, request, price: modelOf(lane.alias)?.price ?? null }], held.secret);
  };

  const newChat = () => {
    generation.current += 1;
    abort.current?.abort();
    abort.current = null;
    setLanes(current => current.map(clearLane));
    setDraft('');
    setAttachments([]);
    setClips([]);
    setAttachProblems([]);
    setTouched(false);
    document.getElementById('playground-draft')?.focus();
  };

  const compare = () => {
    if (lanes.length >= MAX_LANES) return;
    const unused = models.find(candidate => !lanes.some(lane => lane.alias === candidate.alias)) ?? models[0];
    setLanes(current => [...current, newLane(unused?.alias ?? '')]);
  };

  if (!organizationId) return <EmptyState title="Waiting for organization context" text="Select a confirmed organization to try its models." />;
  if (load.state === 'loading') return <p className="muted" role="status">Loading models…</p>;
  if (load.state === 'failed') return <ReportError problem={load.problem} what="models" onRetry={() => void loadModels()} {...signIn} />;
  if ([models, embeddings, imageAliases, transcriptionAliases, speechAliases, realtimeAliases].every(list => list.length === 0)) return <NoCatalog what="The playground sends requests to the models this organization routes." />;

  const comparing = lanes.length > 1;
  const setAlias = (id: number, alias: string) => updateLane(id, lane => ({ ...lane, alias }));
  /** The primary model; any but a chat model ends a comparison, which is
   * chat only. */
  const choosePrimary = (value: string) => {
    const { operation, alias } = pickedModel(value);
    setMode(operation);
    if (operation !== 'chat') setLanes(current => current.slice(0, 1));
    // Another model offers other sizes: its default is chosen.
    setImageForm(current => ({ ...current, option: -1 }));
    setAlias(primary.id, alias);
  };
  const keyStatus = key ? (key.source === 'temporary' ? 'Temporary key' : 'Pasted key') : 'Made on first send';

  return (
    <div className="playground">
      <div className="playground-header">
        <div className="playground-heading">
          <nav aria-label="Breadcrumb">
            <ol className="playground-breadcrumb">
              <li><AppLink to="/admin/models" className="cds--link">Models</AppLink></li>
              <li aria-current="page">{comparing ? 'Comparison' : primary.alias}</li>
            </ol>
          </nav>
          <h2>{comparing ? 'Comparing models' : primary.alias}</h2>
        </div>
        <div className="playground-header-actions">
          <CarbonButton
            type="button"
            kind="tertiary"
            size="md"
            renderIcon={Compare}
            onClick={compare}
            disabled={lanes.length >= MAX_LANES || !chatMode || models.length === 0}
          >
            {comparing ? 'Add a model' : 'Compare models'}
          </CarbonButton>
          <CarbonButton type="button" kind="tertiary" size="md" renderIcon={Code} onClick={() => setCodeOpen(true)}>
            Continue in code
          </CarbonButton>
        </div>
      </div>
      <div className="playground-view">
          <div className="playground-workspace">
            <aside className="playground-rail" aria-label="Settings">
              <div className="playground-rail-group playground-model-picker">
                <Select
                  id="playground-model"
                  field={{ label: 'Model' }}
                  value={pickerValue(
                    embeddingModel ? 'embeddings' : imageModel ? 'images' : transcriptionModel ? 'transcription' : speechModel ? 'speech' : realtimeModel ? 'realtime' : 'chat',
                    primary.alias,
                  )}
                  onChange={event => choosePrimary(event.target.value)}
                >
                  {[embeddings, imageAliases, transcriptionAliases, speechAliases, realtimeAliases].every(list => list.length === 0)
                    ? models.map(candidate => <option key={candidate.alias} value={pickerValue('chat', candidate.alias)}>{candidate.alias}</option>)
                    : (
                      <>
                        {models.length > 0 && (
                          <optgroup label="Chat">
                            {models.map(candidate => <option key={candidate.alias} value={pickerValue('chat', candidate.alias)}>{candidate.alias}</option>)}
                          </optgroup>
                        )}
                        {embeddings.length > 0 && (
                          <optgroup label="Embeddings">
                            {embeddings.map(candidate => <option key={candidate.alias} value={pickerValue('embeddings', candidate.alias)}>{candidate.alias}</option>)}
                          </optgroup>
                        )}
                        {imageAliases.length > 0 && (
                          <optgroup label="Images">
                            {imageAliases.map(candidate => <option key={candidate.alias} value={pickerValue('images', candidate.alias)}>{candidate.alias}</option>)}
                          </optgroup>
                        )}
                        {transcriptionAliases.length > 0 && (
                          <optgroup label="Transcription">
                            {transcriptionAliases.map(candidate => <option key={candidate.alias} value={pickerValue('transcription', candidate.alias)}>{candidate.alias}</option>)}
                          </optgroup>
                        )}
                        {speechAliases.length > 0 && (
                          <optgroup label="Speech">
                            {speechAliases.map(candidate => <option key={candidate.alias} value={pickerValue('speech', candidate.alias)}>{candidate.alias}</option>)}
                          </optgroup>
                        )}
                        {realtimeAliases.length > 0 && (
                          <optgroup label="Realtime voice">
                            {realtimeAliases.map(candidate => <option key={candidate.alias} value={pickerValue('realtime', candidate.alias)}>{candidate.alias}</option>)}
                          </optgroup>
                        )}
                      </>
                    )}
                </Select>
                {shownErrors.alias && <div className="field-error"><span role="alert">{shownErrors.alias}</span></div>}
                {embeddingModel
                  ? <ModelFacts model={embeddingModel} />
                  : imageModel
                    ? <ModelFacts model={imageModel} images />
                    : transcriptionModel || speechModel
                      ? <AudioModelFacts model={(transcriptionModel ?? speechModel)!} />
                      : realtimeModel
                        ? <RealtimeModelFacts model={realtimeModel} />
                      : model && <ModelFacts model={model} cap={model.maxOutputTokens} />}
              </div>

              <Section id="playground-key" title="API key" open={open.key} onToggle={() => toggle('key')} status={keyStatus}>
                <p className="playground-help">
                  The playground calls the inference API like any application, so budgets, rate limits and usage apply as usual. Your admin session is never sent.
                  The key is kept only on this page: reloading or leaving forgets it.
                </p>
                {key ? (
                  <div className="playground-key-held">
                    {key.source === 'temporary'
                      ? <p>Using a temporary key <code>{key.key.public_prefix}…</code> on your service account <code>{playgroundAccountName(userId)}</code>, expiring {formatDate(key.key.expires_at)}.</p>
                      : <p>Using the key you pasted.</p>}
                    <Button variant="ghost" type="button" loading={keyBusy} onClick={() => void forgetKey()}>
                      {key.source === 'temporary' ? 'Revoke key' : 'Forget key'}
                    </Button>
                  </div>
                ) : (
                  <div className="playground-key-choose">
                    <form
                      className="playground-key-paste"
                      onSubmit={event => {
                        event.preventDefault();
                        if (pasted.trim()) {
                          setKey({ source: 'pasted', secret: pasted.trim() });
                          setPasted('');
                          toggle('key', false);
                        }
                      }}
                    >
                      <FormField label="Paste an API key" htmlFor="playground-key-input" hint="A key from Identities with the Inference scope, or the Embeddings scope for embedding models.">
                        <TextInput id="playground-key-input" type="password" autoComplete="off" spellCheck={false} value={pasted} onChange={event => setPasted(event.target.value)} />
                      </FormField>
                      <Button type="submit" variant="primary" disabled={!pasted.trim()}>Use key</Button>
                    </form>
                    <div className="playground-key-temporary">
                      <p>Or create a key for an hour, on a service account of your own, that can only call models (chat, embeddings, images and audio).</p>
                      <CarbonButton type="button" kind="tertiary" size="md" disabled={keyBusy} aria-busy={keyBusy || undefined} className={keyBusy ? 'btn-loading' : undefined} onClick={() => void createTemporaryKey()}>
                        Create temporary key
                      </CarbonButton>
                    </div>
                  </div>
                )}
                {keyProblem && (keyProblem.status === 401
                  ? <SessionExpired action="create a key" {...signIn} />
                  : keyProblem.status === 403
                    ? <Message kind="error">Your role cannot create keys here. Paste a key someone gave you, or ask an organization owner or admin.</Message>
                    : <InlineError problem={keyProblem} />)}
              </Section>

              {imageModel && (
                <Section id="playground-image-parameters" title="Parameters" open={open.parameters} onToggle={() => toggle('parameters')}>
                  <Select
                    id="playground-image-option"
                    field={{ label: 'Size and quality', hint: 'Those every deployment behind the model offers.' }}
                    value={String(imageForm.option)}
                    onChange={event => setImageForm(current => ({ ...current, option: Number(event.target.value) }))}
                  >
                    <option value="-1">{imageModel.options[0] ? `Default (${imageModel.options[0].size} ${imageModel.options[0].quality})` : 'The model’s default'}</option>
                    {imageModel.options.map((option, index) => <option key={index} value={index}>{`${option.size} ${option.quality}`}</option>)}
                  </Select>
                  <FormField label="Images" htmlFor="playground-image-n" hint={`1 to ${MAX_IMAGES_PER_REQUEST}. Some models make one per request.`}>
                    <TextInput id="playground-image-n" inputMode="numeric" value={imageForm.n} onChange={event => setImageForm(current => ({ ...current, n: event.target.value }))} />
                  </FormField>
                  <fieldset className="playground-mode">
                    <legend className="cds--label">Format</legend>
                    {imageFormats.map(format => (
                      <RadioOption key={format} name="playground-image-format" value={format} checked={imageForm.format === format} onChange={() => setImageForm(current => ({ ...current, format }))}>
                        {format.toUpperCase()}
                      </RadioOption>
                    ))}
                  </fieldset>
                  <p className="playground-help">Not every model writes JPEG or WebP; the gateway says when one does not.</p>
                </Section>
              )}

              {transcriptionModel && (
                <Section id="playground-transcribe-parameters" title="Parameters" open={open.parameters} onToggle={() => toggle('parameters')}>
                  <FormField label="Language" htmlFor="playground-transcribe-language" hint="A code such as en; blank to detect it.">
                    <TextInput
                      id="playground-transcribe-language"
                      value={transcribeForm.language}
                      maxLength={16}
                      onChange={event => setTranscribeForm(current => ({ ...current, language: event.target.value }))}
                    />
                  </FormField>
                  <FormField label="Prompt" htmlFor="playground-transcribe-prompt" hint="Words or a style to guide the transcript; blank for none.">
                    <TextArea
                      id="playground-transcribe-prompt"
                      rows={3}
                      value={transcribeForm.prompt}
                      maxLength={4096}
                      onChange={event => setTranscribeForm(current => ({ ...current, prompt: event.target.value }))}
                    />
                  </FormField>
                  <FormField label="Temperature" htmlFor="playground-transcribe-temperature" hint="0 to 1; blank for the model’s default.">
                    <TextInput
                      id="playground-transcribe-temperature"
                      inputMode="decimal"
                      value={transcribeForm.temperature}
                      onChange={event => setTranscribeForm(current => ({ ...current, temperature: event.target.value }))}
                    />
                  </FormField>
                </Section>
              )}

              {speechModel && (
                <Section id="playground-speech-parameters" title="Parameters" open={open.parameters} onToggle={() => toggle('parameters')}>
                  <FormField label="Voice" htmlFor="playground-speech-voice" hint="One of the model’s voices: alloy, nova… for OpenAI; Kore, Puck… for Gemini.">
                    <TextInput
                      id="playground-speech-voice"
                      value={speechForm.voice}
                      placeholder={defaultVoice(speechModel.family)}
                      maxLength={64}
                      onChange={event => setSpeechForm(current => ({ ...current, voice: event.target.value }))}
                    />
                  </FormField>
                  <fieldset className="playground-mode">
                    <legend className="cds--label">Format</legend>
                    {speechFormats.map(format => (
                      <RadioOption key={format} name="playground-speech-format" value={format} checked={speechForm.format === format} onChange={() => setSpeechForm(current => ({ ...current, format }))}>
                        {format.toUpperCase()}
                      </RadioOption>
                    ))}
                  </fieldset>
                  <FormField label="Speed" htmlFor="playground-speech-speed" hint="0.25 to 4; blank for normal. OpenAI only.">
                    <TextInput
                      id="playground-speech-speed"
                      inputMode="decimal"
                      value={speechForm.speed}
                      onChange={event => setSpeechForm(current => ({ ...current, speed: event.target.value }))}
                    />
                  </FormField>
                  <FormField label="Instructions" htmlFor="playground-speech-instructions" hint="How to speak, such as “calm and slow”; blank for none. Not every model takes them.">
                    <TextArea
                      id="playground-speech-instructions"
                      rows={2}
                      value={speechForm.instructions}
                      maxLength={4096}
                      onChange={event => setSpeechForm(current => ({ ...current, instructions: event.target.value }))}
                    />
                  </FormField>
                </Section>
              )}

              {realtimeModel && (
                <Section id="playground-voice-parameters" title="Parameters" open={open.parameters} onToggle={() => toggle('parameters')} status="Set when a session starts">
                  <Select
                    id="playground-voice-voice"
                    field={{ label: 'Voice', hint: 'The model’s voice; it cannot change once the model has spoken.' }}
                    value={voiceForm.voice}
                    onChange={event => setVoiceForm(current => ({ ...current, voice: event.target.value }))}
                  >
                    {realtimeVoices.map(voice => <option key={voice} value={voice}>{voice}</option>)}
                  </Select>
                  <FormField label="Instructions" htmlFor="playground-voice-instructions" hint="How the model behaves, such as “answer in one sentence”; blank for its own.">
                    <TextArea
                      id="playground-voice-instructions"
                      rows={3}
                      value={voiceForm.instructions}
                      maxLength={16384}
                      onChange={event => setVoiceForm(current => ({ ...current, instructions: event.target.value }))}
                    />
                  </FormField>
                  <CheckOption id="playground-voice-mic" checked={voiceForm.mic} onChange={() => setVoiceForm(current => ({ ...current, mic: !current.mic }))}>
                    Microphone: talk to the model (or type, below)
                  </CheckOption>
                  <CheckOption id="playground-voice-transcribe" checked={voiceForm.transcribe} onChange={() => setVoiceForm(current => ({ ...current, transcribe: !current.transcribe }))}>
                    Transcribe what I say ({TRANSCRIPTION_MODEL}), for the transcript and the trace
                  </CheckOption>
                </Section>
              )}

              {chatMode && <>
                <Section id="playground-instructions" title="System prompt" open={open.instructions} onToggle={() => toggle('instructions')}>
                  <TextArea
                    id="playground-system"
                    aria-label="Instructions (system prompt)"
                    rows={5}
                    placeholder="You are an AI assistant that helps people find information."
                    value={system}
                    maxLength={131072}
                    onChange={event => setSystem(event.target.value)}
                  />
                  <p className="playground-help">Sent as the system message before the conversation; leave it empty for none.</p>
                </Section>

                <Section id="playground-parameters" title="Parameters" open={open.parameters} onToggle={() => toggle('parameters')}>
                  <FormField label="Max tokens" htmlFor="playground-max-tokens" error={shownErrors.maxTokens} hint={`Up to ${Math.min(MAX_TOKENS_LIMIT, model?.maxOutputTokens ?? MAX_TOKENS_LIMIT)}; blank for the model’s default.`}>
                    <TextInput id="playground-max-tokens" inputMode="numeric" value={maxTokens} onChange={event => setMaxTokens(event.target.value)} />
                  </FormField>
                  <FormField label="Temperature" htmlFor="playground-temperature" error={shownErrors.temperature} hint="0 to 2; blank for the model’s default.">
                    <TextInput id="playground-temperature" inputMode="decimal" value={temperature} onChange={event => setTemperature(event.target.value)} />
                  </FormField>
                </Section>

                <Section
                  id="playground-tools"
                  title="Tools"
                  open={open.tools}
                  onToggle={() => toggle('tools')}
                  status={tools.length === 0 ? 'None' : tools.length === 1 ? '1 tool' : `${tools.length} tools`}
                >
                  <ToolsEditor
                    tools={tools}
                    onTools={setTools}
                    toolChoice={toolChoice}
                    onToolChoice={setToolChoice}
                    parallel={parallel}
                    onParallel={setParallel}
                    error={shownErrors.tools}
                    unsupported={lanes.map(lane => modelOf(lane.alias)).filter((candidate): candidate is PlaygroundModel => Boolean(candidate && !candidate.tools)).map(candidate => candidate.alias)}
                  />
                </Section>

                <Section id="playground-advanced" title="Advanced" open={open.advanced} onToggle={() => toggle('advanced')} status={stream ? 'Streamed' : 'All at once'}>
                  <fieldset className="playground-mode">
                    <legend className="cds--label">Response</legend>
                    <RadioOption name="playground-stream" value="stream" checked={stream} onChange={() => setStream(true)}>Streamed</RadioOption>
                    <RadioOption name="playground-stream" value="unary" checked={!stream} onChange={() => setStream(false)}>All at once</RadioOption>
                  </fieldset>
                  <p className="playground-help">Streamed replies also report the time to the first token.</p>
                </Section>
              </>}
            </aside>

            {realtimeModel ? (
              <VoicePane
                key={realtimeModel.alias}
                model={realtimeModel}
                settings={voiceForm}
                mic={voiceForm.mic}
                keyForSending={async () => (await keyForSending())?.secret ?? null}
                hasKey={key !== null}
                keyBusy={keyBusy}
                onNeedKey={() => toggle('key', true)}
              />
            ) : transcriptionModel ? (
              <TranscribePane
                key={transcriptionModel.alias}
                model={transcriptionModel}
                clip={transcribeClip}
                onClip={setTranscribeClip}
                request={transcribeBuilt.request}
                error={transcribeBuilt.error}
                keyForSending={async () => (await keyForSending())?.secret ?? null}
                hasKey={key !== null}
                keyBusy={keyBusy}
                onNeedKey={() => toggle('key', true)}
              />
            ) : speechModel ? (
              <SpeechPane
                key={speechModel.alias}
                model={speechModel}
                input={speechForm.input}
                onInput={input => setSpeechForm(current => ({ ...current, input }))}
                request={speechBuilt.request}
                error={speechBuilt.error}
                keyForSending={async () => (await keyForSending())?.secret ?? null}
                hasKey={key !== null}
                keyBusy={keyBusy}
                onNeedKey={() => toggle('key', true)}
              />
            ) : imageModel ? (
              <ImagesPane
                key={imageModel.alias}
                model={imageModel}
                prompt={imageForm.prompt}
                onPrompt={prompt => setImageForm(current => ({ ...current, prompt }))}
                request={imageBuilt.request}
                error={imageBuilt.error}
                keyForSending={async () => (await keyForSending())?.secret ?? null}
                hasKey={key !== null}
                keyBusy={keyBusy}
                onNeedKey={() => toggle('key', true)}
              />
            ) : embeddingModel ? (
              <EmbeddingsPane
                // A new model starts a new pane: its results, and a request
                // still running, belong to the model before.
                key={embeddingModel.alias}
                model={embeddingModel}
                text={embedText}
                onText={setEmbedText}
                keyForSending={async () => (await keyForSending())?.secret ?? null}
                hasKey={key !== null}
                keyBusy={keyBusy}
                onNeedKey={() => toggle('key', true)}
              />
            ) : (
              <section className="playground-stage" aria-label="Conversation" aria-busy={sending}>
                <div className="playground-stage-bar">
                  <div className="playground-stage-title">
                    <h3>{comparing ? `${lanes.length} models` : 'Conversation'}</h3>
                    {comparing && <span className="playground-help">One message goes to each model, as its own request.</span>}
                  </div>
                  <SessionStats alias={primary.alias} lanes={lanes} />
                  <div className="playground-stage-actions">
                    {comparing && <Button type="button" variant="ghost" onClick={() => setLanes(current => current.slice(0, 1))}>Stop comparing</Button>}
                    <CarbonButton type="button" kind="ghost" size="md" renderIcon={Renew} onClick={newChat}>New chat</CarbonButton>
                  </div>
                </div>
                <div className={`playground-lanes${comparing ? ' playground-lanes-compare' : ''}`}>
                  {lanes.map((lane, index) => (
                    <LaneView
                      key={lane.id}
                      lane={lane}
                      index={index}
                      comparing={comparing}
                      models={models}
                      onAlias={alias => setAlias(lane.id, alias)}
                      onRetry={!sending && lane.failedPrompt !== null ? () => void retry(lane) : undefined}
                      onToolResults={!sending ? results => void continueWith(lane, results) : undefined}
                      onResume={!sending && lane.failedPrompt === null && lane.entries.at(-1)?.role === 'tool' ? () => void resume(lane) : undefined}
                      onRemove={index > 0 ? () => setLanes(current => current.filter(other => other.id !== lane.id)) : undefined}
                    />
                  ))}
                </div>
                <form
                  className="playground-composer"
                  noValidate
                  onSubmit={event => { event.preventDefault(); void send(); }}
                  onDragOver={event => { if (event.dataTransfer.types.includes('Files')) event.preventDefault(); }}
                  onDrop={event => {
                    const files = [...event.dataTransfer.files];
                    if (files.length === 0) return;
                    event.preventDefault();
                    void attach(files);
                  }}
                >
                  <Attachments
                    images={attachments}
                    clips={clips}
                    problems={attachProblems}
                    onRemove={index => { setAttachments(current => current.filter((_, at) => at !== index)); setAttachProblems([]); }}
                    onRemoveClip={index => { setClips(current => current.filter((_, at) => at !== index)); setAttachProblems([]); }}
                    unsupported={attachments.length ? lanes.map(lane => modelOf(lane.alias)).filter((candidate): candidate is PlaygroundModel => Boolean(candidate && !candidate.images)).map(candidate => candidate.alias) : []}
                    unsupportedAudio={clips.length ? lanes.map(lane => modelOf(lane.alias)).filter((candidate): candidate is PlaygroundModel => Boolean(candidate && !candidate.audio)).map(candidate => candidate.alias) : []}
                    bodyBytes={imagesBodyBytes([...primary.entries, { images: attachments }]) + audioBodyBytes([...primary.entries, { audio: clips }])}
                  />
                  <TextArea
                    id="playground-draft"
                    aria-label="Message"
                    placeholder={comparing ? 'Message the models…' : 'Message the model…'}
                    rows={3}
                    value={draft}
                    maxLength={131072}
                    onChange={event => setDraft(event.target.value)}
                    onPaste={event => {
                      // Pasted images and audio attach; pasted text is typed as usual.
                      const files = [...event.clipboardData.files].filter(file => file.type.startsWith('image/') || file.type.startsWith('audio/'));
                      if (files.length === 0) return;
                      event.preventDefault();
                      void attach(files);
                    }}
                    onKeyDown={event => {
                      // Enter sends; Shift+Enter is a new line; an IME's Enter
                      // only finishes its composition.
                      if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
                        event.preventDefault();
                        event.currentTarget.form?.requestSubmit();
                      }
                    }}
                  />
                  {shownErrors.messages && <div className="field-error"><span role="alert">{shownErrors.messages}</span></div>}
                  <div className="playground-composer-bar">
                    <div className="playground-composer-notes">
                      <p className="playground-help">Enter sends, Shift+Enter adds a line. Paste, drop or attach images, or WAV and MP3 audio. AI-generated content may be incorrect.</p>
                      {!key && <NoKeyYet onNeedKey={() => toggle('key', true)} />}
                    </div>
                    <div className="playground-composer-actions">
                      <AttachButton onFiles={files => void attach(files)} disabled={attachments.length >= MAX_IMAGES && clips.length >= MAX_AUDIO_CLIPS} />
                      {sending
                        ? <CarbonButton type="button" kind="secondary" size="md" renderIcon={StopFilled} onClick={() => abort.current?.abort()}>Stop</CarbonButton>
                        : <CarbonButton type="submit" kind="primary" size="md" renderIcon={SendFilled} disabled={keyBusy}>Send</CarbonButton>}
                    </div>
                  </div>
                </form>
              </section>
            )}
          </div>
      </div>

      <CodeDialog
        open={codeOpen}
        onClose={() => setCodeOpen(false)}
        alias={primary.alias}
        request={codeRequest(primaryRequest)}
        stream={stream}
        heldKey={key?.secret ?? null}
        embeddingInputs={embeddingModel ? embeddingInputs(embedText).inputs.slice(0, MAX_EMBEDDING_INPUTS) : null}
        imageRequest={imageModel ? imageBuilt.request : null}
        transcriptionRequest={transcriptionModel ? transcribeBuilt.request : null}
        speechRequest={speechModel ? speechBuilt.request : null}
        voice={realtimeModel ? { model: realtimeModel.alias, voice: voiceForm.voice } : null}
      />
    </div>
  );
}

/** A square Carbon icon button, named for assistive technology. */
function IconButton({ label, children, onClick, pressed, type = 'button', disabled }: {
  label: string;
  children: React.ReactNode;
  onClick?: () => void;
  pressed?: boolean;
  type?: 'button' | 'submit';
  disabled?: boolean;
}) {
  return (
    <button
      type={type}
      className={`cds--btn cds--btn--ghost cds--btn--icon-only cds--btn--md playground-icon${pressed ? ' is-pressed' : ''}`}
      aria-label={label}
      title={label}
      aria-pressed={pressed}
      disabled={disabled}
      onClick={onClick}
    >
      {React.isValidElement(children) ? React.cloneElement(children as React.ReactElement<{ 'aria-hidden'?: boolean }>, { 'aria-hidden': true }) : children}
    </button>
  );
}

/** A collapsible group of the settings rail, in the manner of Carbon's
 * accordion: the heading's button opens it, a short status sits beside it. */
function Section({ id, title, open, onToggle, status, children }: {
  id: string;
  title: string;
  open: boolean;
  onToggle: () => void;
  status?: string;
  children: React.ReactNode;
}) {
  return (
    <section className="playground-section" aria-labelledby={`${id}-heading`}>
      <div className="playground-section-head">
        <h3 id={`${id}-heading`} className="playground-section-heading">
          <button type="button" className="playground-section-toggle" aria-expanded={open} aria-controls={`${id}-body`} onClick={onToggle}>
            {open ? <ChevronUp aria-hidden="true" /> : <ChevronDown aria-hidden="true" />}
            <span>{title}</span>
          </button>
        </h3>
        {status && <span className="playground-section-status">{status}</span>}
      </div>
      <div id={`${id}-body`} className="playground-section-body" hidden={!open}>{children}</div>
    </section>
  );
}

/** A catalog price per million tokens, in the price's currency. */
const perMillion = (minorPerToken: number, currency: string) => formatMoney(minorPerToken * 1_000_000, currency);

/** What the alias is: its model, where it runs, its output cap and price. */
function ModelFacts({ model, cap, images }: { model: PlaygroundModel | EmbeddingModel | ImageGenerationModel; cap?: number | null; images?: boolean }) {
  if (images) return <ImageModelFacts model={model as ImageGenerationModel} />;
  const where = model.deployments > 1 ? `${model.deployments} deployments` : model.location ?? model.deploymentName;
  return (
    <dl className="playground-model-facts">
      <div><dt>Model</dt><dd>{model.model}</dd></div>
      <div><dt>Runs on</dt><dd>{where}</dd></div>
      {cap !== undefined && <div><dt>Output cap</dt><dd>{cap === null ? 'Not set' : `${cap} tokens`}</dd></div>}
      <div>
        <dt>Price per 1M tokens</dt>
        <dd>{model.price
          ? `${perMillion(model.price.input_minor_per_token, model.price.currency)} in${cap !== undefined ? ` · ${perMillion(model.price.output_minor_per_token, model.price.currency)} out` : ''}`
          : 'No price in the catalog'}
        </dd>
      </div>
    </dl>
  );
}

/** What an image alias is: its model, where it runs and how it is priced. */
function ImageModelFacts({ model }: { model: ImageGenerationModel }) {
  const where = model.deployments > 1 ? `${model.deployments} deployments` : model.location ?? model.deploymentName;
  const perImage = model.price?.image_prices ?? [];
  return (
    <dl className="playground-model-facts">
      <div><dt>Model</dt><dd>{model.model}</dd></div>
      <div><dt>Runs on</dt><dd>{where}</dd></div>
      <div>
        <dt>Price</dt>
        <dd>{!model.price
          ? 'No price in the catalog'
          : perImage.length
            ? perImage.map(item => `${item.size} ${item.quality}: ${formatMoney(item.minor_per_image, model.price!.currency)}`).join(' · ')
            : `${perMillion(model.price.input_minor_per_token, model.price.currency)} in · ${perMillion(model.price.output_minor_per_token, model.price.currency)} out, per 1M tokens`}
        </dd>
      </div>
    </dl>
  );
}

/** What an audio alias is: its model, where it runs and how it is priced. */
function AudioModelFacts({ model }: { model: AudioModel }) {
  const where = model.deployments > 1 ? `${model.deployments} deployments` : model.location ?? model.deploymentName;
  const units = audioPricesText(model.price, model.price?.currency ?? 'USD');
  const tokens = model.price && (model.price.input_minor_per_token || model.price.output_minor_per_token)
    ? `${perMillion(model.price.input_minor_per_token, model.price.currency)} in · ${perMillion(model.price.output_minor_per_token, model.price.currency)} out, per 1M tokens`
    : null;
  return (
    <dl className="playground-model-facts">
      <div><dt>Model</dt><dd>{model.model}</dd></div>
      <div><dt>Runs on</dt><dd>{where}</dd></div>
      <div>
        <dt>Price</dt>
        <dd>{!model.price ? 'No price in the catalog' : [...units, ...(tokens ? [tokens] : [])].join(' · ') || 'Free'}</dd>
      </div>
    </dl>
  );
}

/** What a realtime alias is: its model, where it runs, its limits and
 * price (D-039). */
function RealtimeModelFacts({ model }: { model: RealtimeModel }) {
  const where = model.deployments > 1 ? `${model.deployments} deployments` : model.location ?? model.deploymentName;
  const price = model.price;
  const tokens = price ? `${perMillion(price.input_minor_per_token, price.currency)} in · ${perMillion(price.output_minor_per_token, price.currency)} out, per 1M tokens` : null;
  return (
    <dl className="playground-model-facts">
      <div><dt>Model</dt><dd>{model.model}</dd></div>
      <div><dt>Runs on</dt><dd>{where}</dd></div>
      <div><dt>Sessions</dt><dd>{`Up to ${sessionLength(model.maxSessionSeconds)}`}{model.maxOutputTokens !== null ? ` · ${model.maxOutputTokens} tokens per response` : ''}</dd></div>
      <div>
        <dt>Price</dt>
        <dd>{!price ? 'No price in the catalog' : [...(tokens ? [tokens] : []), ...audioPricesText(price, price.currency)].join(' · ')}</dd>
      </div>
    </dl>
  );
}

function LaneView({ lane, index, comparing, models, onAlias, onRemove, onRetry, onToolResults, onResume }: {
  lane: Lane;
  index: number;
  comparing: boolean;
  models: PlaygroundModel[];
  onAlias: (alias: string) => void;
  onRemove?: () => void;
  onRetry?: () => void;
  /** Answers the reply's tool calls, by call id, and continues. */
  onToolResults?: (results: Map<string, string>) => void;
  /** Sends the conversation on after tool results that did not go (it
   * failed, was stopped, or had no key). */
  onResume?: () => void;
}) {
  const end = useRef<HTMLDivElement>(null);
  useEffect(() => { end.current?.scrollIntoView?.({ block: 'nearest' }); }, [lane.entries.length, lane.partial, lane.pending, lane.partialCalls]);
  const waiting = lane.sending ? [] : unansweredCalls(lane.entries);
  const sendingOn = lane.sending && lane.pending === null;
  const empty = lane.entries.length === 0 && lane.pending === null && !lane.failure;
  return (
    <div className="playground-lane playground-reply" aria-label={comparing ? `Model ${index + 1}: ${lane.alias}` : undefined} role={comparing ? 'group' : undefined}>
      {comparing && (
        <div className="playground-lane-head">
          <Select aria-label={`Model ${index + 1}`} value={lane.alias} onChange={event => onAlias(event.target.value)}>
            {models.map(candidate => <option key={candidate.alias} value={candidate.alias}>{candidate.alias}</option>)}
          </Select>
          {onRemove && <IconButton label={`Remove ${lane.alias} from the comparison`} onClick={onRemove}><Close /></IconButton>}
        </div>
      )}
      {empty ? (
        <div className="playground-empty">
          <p className="playground-empty-title">What do you want to chat about?</p>
          <p className="playground-help">Each reply shows its tokens, its cost at the catalog price, its latency and a link to its trace.</p>
        </div>
      ) : (
        <div className="playground-turns">
          {lane.entries.map((entry, at) => <Turn key={at} entry={entry} />)}
          {lane.pending !== null && <Turn entry={{ role: 'user', content: lane.pending, images: lane.pendingImages, audio: lane.pendingAudio }} />}
          {(lane.pending !== null || sendingOn) && (
            <div className="playground-turn playground-turn-assistant">
              <span className="playground-turn-role">Assistant</span>
              {(lane.partial || lane.partialCalls.length === 0) && <div className="playground-output">{lane.partial || '…'}</div>}
              {lane.partialCalls.length > 0 && <ToolCalls calls={lane.partialCalls} />}
            </div>
          )}
          {waiting.length > 0 && <ToolResults key={waiting.map(call => call.id).join(' ')} calls={waiting} onSubmit={onToolResults} />}
          {onResume && (
            <div><Button type="button" variant="ghost" onClick={onResume}>{lane.failure ? 'Retry' : 'Continue'}</Button></div>
          )}
          {lane.failedPrompt !== null && <Turn entry={{ role: 'user', content: lane.failedPrompt, images: lane.failedImages, audio: lane.failedAudio }} />}
          {lane.failure && <PlaygroundFailure failure={lane.failure} />}
          {lane.failedPrompt !== null && onRetry && (
            <div><Button type="button" variant="ghost" onClick={onRetry}>Retry</Button></div>
          )}
          <div ref={end} />
        </div>
      )}
      <p className="sr-only" role="status">{lane.sending ? `Waiting for ${lane.alias}.` : ''}</p>
    </div>
  );
}

const roleLabels: Record<string, string> = { user: 'You', assistant: 'Assistant', developer: 'Developer', system: 'System', tool: 'Tool result' };

/** A JSON text indented, when it parses; else as it is. */
function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/** The calls of an assistant turn: each function's name and arguments. */
function ToolCalls({ calls }: { calls: ToolCall[] }) {
  return (
    <ul className="playground-tool-calls" aria-label="Tool calls">
      {calls.map((call, at) => (
        <li key={call.id || at} className="playground-tool-call">
          <div className="playground-tool-call-head">
            <span className="playground-meta-label">Calls</span> <code>{call.function.name || '…'}</code>
            {call.id && <span className="playground-help"> · {call.id}</span>}
          </div>
          <pre className="playground-tool-arguments"><code>{prettyJson(call.function.arguments) || '{}'}</code></pre>
        </li>
      ))}
    </ul>
  );
}

/** What the person's code would answer each call with, to continue. */
function ToolResults({ calls, onSubmit }: { calls: ToolCall[]; onSubmit?: (results: Map<string, string>) => void }) {
  const [results, setResults] = useState<Record<string, string>>({});
  const id = React.useId();
  return (
    <form
      className="playground-tool-results"
      noValidate
      onSubmit={event => {
        event.preventDefault();
        onSubmit?.(new Map(calls.map(call => [call.id, results[call.id] ?? ''])));
      }}
    >
      <p className="playground-help">The model is waiting for these results. Run each call yourself and enter what it returned, often JSON.</p>
      {calls.map((call, at) => (
        <FormField key={call.id} label={`Result of ${call.function.name}`} htmlFor={`${id}-${at}`}>
          <TextArea
            id={`${id}-${at}`}
            rows={3}
            className="playground-code-input"
            placeholder='{"temperature": 21}'
            value={results[call.id] ?? ''}
            maxLength={131072}
            onChange={event => setResults(current => ({ ...current, [call.id]: event.target.value }))}
          />
        </FormField>
      ))}
      <div><Button type="submit" disabled={!onSubmit}>{calls.length === 1 ? 'Send result' : 'Send results'}</Button></div>
    </form>
  );
}

/** The Tools section: the functions the model may call (D-032), whether
 * it must call one, and whether a reply may make several calls. */
function ToolsEditor({ tools, onTools, toolChoice, onToolChoice, parallel, onParallel, error, unsupported }: {
  tools: ToolDraft[];
  onTools: (tools: ToolDraft[]) => void;
  toolChoice: string;
  onToolChoice: (choice: string) => void;
  parallel: boolean;
  onParallel: (parallel: boolean) => void;
  error?: string;
  /** The aliases on screen whose deployments do not all take tools. */
  unsupported: string[];
}) {
  const { problems } = buildTools(tools);
  const set = (key: number, change: Partial<ToolDraft>) => onTools(tools.map(tool => (tool.key === key ? { ...tool, ...change } : tool)));
  const names = tools.map(tool => tool.name.trim()).filter(name => TOOL_NAME.test(name));
  return (
    <>
      <p className="playground-help">Functions the model may call. A reply that calls one waits for you to enter its result.</p>
      {tools.length > 0 && unsupported.length > 0 && (
        <Message kind="warning" title="Not every model takes tools">
          {`${unsupported.join(', ')} ${unsupported.length === 1 ? 'refuses' : 'refuse'} requests with tools; the catalog marks which deployments take them.`}
        </Message>
      )}
      {tools.map((tool, at) => (
        <fieldset key={tool.key} className="playground-tool">
          <legend className="cds--label">{`Tool ${at + 1}`}</legend>
          <FormField label="Name" htmlFor={`playground-tool-${tool.key}-name`} error={problems.get(tool.key)}>
            <TextInput id={`playground-tool-${tool.key}-name`} value={tool.name} maxLength={64} placeholder="get_weather" onChange={event => set(tool.key, { name: event.target.value })} />
          </FormField>
          <FormField label="Description" htmlFor={`playground-tool-${tool.key}-description`} hint="What it does and when to call it.">
            <TextArea id={`playground-tool-${tool.key}-description`} rows={2} value={tool.description} onChange={event => set(tool.key, { description: event.target.value })} />
          </FormField>
          <FormField label="Parameters (JSON Schema)" htmlFor={`playground-tool-${tool.key}-parameters`} hint="An object schema; blank for none.">
            <TextArea
              id={`playground-tool-${tool.key}-parameters`}
              className="playground-code-input"
              rows={7}
              spellCheck={false}
              value={tool.parameters}
              onChange={event => set(tool.key, { parameters: event.target.value })}
            />
          </FormField>
          <Button type="button" variant="ghost" onClick={() => onTools(tools.filter(other => other.key !== tool.key))}>{`Remove tool ${at + 1}`}</Button>
        </fieldset>
      ))}
      <div>
        <Button
          type="button"
          variant="ghost"
          disabled={tools.length >= MAX_TOOLS}
          onClick={() => onTools([...tools, tools.length === 0
            ? { key: ++toolKeys, name: 'get_weather', description: 'The current weather in a city.', parameters: EXAMPLE_PARAMETERS }
            : { key: ++toolKeys, name: '', description: '', parameters: '{\n  "type": "object",\n  "properties": {}\n}' }])}
        >
          Add tool
        </Button>
      </div>
      {tools.length > 0 && (
        <>
          <Select id="playground-tool-choice" field={{ label: 'Tool choice' }} value={toolChoice} onChange={event => onToolChoice(event.target.value)}>
            <option value="auto">The model decides</option>
            <option value="required">Call at least one tool</option>
            <option value="none">Call no tool</option>
            {names.map(name => <option key={name} value={`function:${name}`}>{`Call ${name}`}</option>)}
            {toolChoice.startsWith('function:') && !names.includes(toolChoice.slice('function:'.length)) && (
              <option value={toolChoice}>{`Call ${toolChoice.slice('function:'.length)} (no such tool)`}</option>
            )}
          </Select>
          <CheckOption id="playground-parallel" checked={parallel} onChange={event => onParallel(event.target.checked)}>
            Allow several calls in one reply
          </CheckOption>
        </>
      )}
      {error && <div className="field-error"><span role="alert">{error}</span></div>}
    </>
  );
}

function Turn({ entry }: { entry: Entry }) {
  const reply = entry.reply;
  const cost = reply ? estimateCost(reply.usage, reply.price) : null;
  const money = cost !== null && reply?.price ? formatMoney(Math.round(cost), reply.price.currency) : null;
  const tracesLink = reply ? `/admin/traces${writeView('', 'traces', { ...emptyView, search: reply.requestId ?? reply.alias })}` : '';
  return (
    <div className={`playground-turn playground-turn-${entry.role}`}>
      <span className="playground-turn-role">
        {roleLabels[entry.role] ?? entry.role}
        {entry.role === 'tool' && entry.tool_call_id && <span className="playground-help"> · {entry.tool_call_id}</span>}
      </span>
      {entry.images?.length ? <ImageStrip images={entry.images} /> : null}
      {entry.audio?.length ? <ClipList clips={entry.audio} /> : null}
      {(entry.content || (!entry.tool_calls?.length && !entry.images?.length && !entry.audio?.length)) && <div className="playground-output">{entry.content}</div>}
      {entry.tool_calls?.length ? <ToolCalls calls={entry.tool_calls} /> : null}
      {reply?.refusal && <Message kind="warning" title="The model refused">{reply.refusal}</Message>}
      {reply && (
        <div className="playground-meta">
          <ul className="playground-meta-list" aria-label="About this reply">
            <li><span className="playground-meta-label">Tokens</span> {reply.usage ? `${reply.usage.input_tokens} in · ${reply.usage.output_tokens} out` : 'No usage'}</li>
            <li><span className="playground-meta-label">Cost</span> {money ?? '—'}</li>
            <li><span className="playground-meta-label">Latency</span> {Math.round(reply.totalMs)} ms</li>
            <li><AppLink to={tracesLink} className="cds--link">View trace</AppLink></li>
          </ul>
          <details className="playground-facts-box">
            <summary>Details</summary>
            <dl className="playground-facts">
              <div><dt>Finish reason</dt><dd>{reply.finishReason ?? '—'}</dd></div>
              <div>
                <dt>Tokens</dt>
                <dd>{reply.usage
                  ? `${reply.usage.input_tokens} in · ${reply.usage.output_tokens} out${reply.usage.cached_input_tokens ? ` · ${reply.usage.cached_input_tokens} cached` : ''}${reply.usage.reasoning_tokens ? ` · ${reply.usage.reasoning_tokens} reasoning` : ''}${reply.usage.audio_input_tokens ? ` · ${reply.usage.audio_input_tokens} audio in` : ''}`
                  : '—'}
                </dd>
              </div>
              <div><dt>Cost at catalog price</dt><dd>{money ?? '—'}</dd></div>
              <div><dt>Latency</dt><dd>{reply.firstTokenMs !== null ? `${Math.round(reply.firstTokenMs)} ms to first token · ` : ''}{Math.round(reply.totalMs)} ms total</dd></div>
              <div>
                <dt>Request id</dt>
                <dd>{reply.requestId ? <><code>{reply.requestId}</code> <CopyButton text={reply.requestId} label="Copy request id" /></> : '—'}</dd>
              </div>
            </dl>
            <p className="playground-help">The ledger settles the actual charge.</p>
          </details>
        </div>
      )}
    </div>
  );
}


/** A message's images, small. */
function ImageStrip({ images, onRemove }: { images: ChatImage[]; onRemove?: (index: number) => void }) {
  return (
    <ul className="playground-images" aria-label={images.length === 1 ? '1 image' : `${images.length} images`}>
      {images.map((image, index) => (
        <li key={index} className="playground-image">
          <img src={image.dataUrl} alt={image.name} title={`${image.name} · ${formatBytes(image.bytes)}${image.width ? ` · ${image.width}×${image.height}` : ''}`} />
          {onRemove && (
            <button type="button" className="playground-image-remove" aria-label={`Remove ${image.name}`} title={`Remove ${image.name}`} onClick={() => onRemove(index)}>
              <Close aria-hidden="true" />
            </button>
          )}
        </li>
      ))}
    </ul>
  );
}

/** A message's audio clips (D-038), each with a player. */
function ClipList({ clips, onRemove }: { clips: ChatAudio[]; onRemove?: (index: number) => void }) {
  return (
    <ul className="playground-clips" aria-label={clips.length === 1 ? '1 audio clip' : `${clips.length} audio clips`}>
      {clips.map((clip, index) => (
        <li key={index} className="playground-clip">
          <audio controls preload="metadata" src={clip.dataUrl} aria-label={clip.name} />
          <span className="playground-help">
            {`${clip.name} · ${clip.format.toUpperCase()} · ${formatBytes(clip.bytes)}${clip.durationMs !== undefined ? ` · ${(clip.durationMs / 1000).toFixed(1)} s` : ''}`}
          </span>
          {onRemove && (
            <button type="button" className="playground-image-remove" aria-label={`Remove ${clip.name}`} title={`Remove ${clip.name}`} onClick={() => onRemove(index)}>
              <Close aria-hidden="true" />
            </button>
          )}
        </li>
      ))}
    </ul>
  );
}

/** The composer's attached images and audio clips, with what could not be
 * attached and whether the models on screen read images and hear audio. */
function Attachments({ images, clips, problems, onRemove, onRemoveClip, unsupported, unsupportedAudio, bodyBytes }: {
  images: ChatImage[];
  clips: ChatAudio[];
  problems: string[];
  onRemove: (index: number) => void;
  onRemoveClip: (index: number) => void;
  /** The aliases on screen whose deployments do not all read images. */
  unsupported: string[];
  /** Those whose deployments do not all hear audio. */
  unsupportedAudio: string[];
  /** How large the request's images and clips make its body. */
  bodyBytes: number;
}) {
  if (images.length === 0 && clips.length === 0 && problems.length === 0) return null;
  return (
    <div className="playground-attachments">
      {images.length > 0 && <ImageStrip images={images} onRemove={onRemove} />}
      {clips.length > 0 && <ClipList clips={clips} onRemove={onRemoveClip} />}
      {problems.map(problem => <div key={problem} className="field-error"><span role="alert">{problem}</span></div>)}
      {unsupported.length > 0 && (
        <Message kind="warning" title="Not every model reads images">
          {`${unsupported.join(', ')} ${unsupported.length === 1 ? 'refuses' : 'refuse'} messages with images; the catalog marks which deployments read them.`}
        </Message>
      )}
      {unsupportedAudio.length > 0 && (
        <Message kind="warning" title="Not every model hears audio">
          {`${unsupportedAudio.join(', ')} ${unsupportedAudio.length === 1 ? 'refuses' : 'refuse'} messages with audio; the catalog marks which deployments hear it.`}
        </Message>
      )}
      {bodyBytes > DEFAULT_BODY_LIMIT && (
        <p className="playground-help">{`The attachments make the request about ${formatBytes(bodyBytes)}; the gateway takes ${formatBytes(DEFAULT_BODY_LIMIT)} unless its operator raised the limit.`}</p>
      )}
    </div>
  );
}

/** Opens the file picker for images and audio clips. */
function AttachButton({ onFiles, disabled }: { onFiles: (files: File[]) => void; disabled?: boolean }) {
  const input = useRef<HTMLInputElement>(null);
  return (
    <>
      <input
        ref={input}
        type="file"
        accept="image/png,image/jpeg,image/gif,image/webp,audio/wav,audio/x-wav,audio/mpeg,.wav,.mp3"
        multiple
        hidden
        data-testid="playground-attach-input"
        onChange={event => {
          const files = [...(event.target.files ?? [])];
          // The same file can be chosen again after it is removed.
          event.target.value = '';
          onFiles(files);
        }}
      />
      <IconButton label="Attach images or audio" disabled={disabled} onClick={() => input.current?.click()}><Attachment /></IconButton>
    </>
  );
}

/** This page's replies at a glance, in the conversation's corner: how many,
 * their tokens and what they cost at the catalog price; with links to every
 * application's requests to the alias. */
function SessionStats({ alias, lanes }: { alias: string; lanes: Lane[] }) {
  const replies = lanes.flatMap(lane => lane.entries.flatMap(entry => (entry.reply ? [entry.reply] : [])));
  const totals = new Map<string, number>();
  let input = 0;
  let output = 0;
  for (const reply of replies) {
    input += reply.usage?.input_tokens ?? 0;
    output += reply.usage?.output_tokens ?? 0;
    const cost = estimateCost(reply.usage, reply.price);
    if (cost !== null && reply.price) totals.set(reply.price.currency, (totals.get(reply.price.currency) ?? 0) + cost);
  }
  return (
    <div className="playground-stats" role="group" aria-label="This session">
      <dl>
        <div><dt>Replies</dt><dd>{replies.length}</dd></div>
        <div><dt>Tokens</dt><dd>{input} in · {output} out</dd></div>
        <div><dt>Cost</dt><dd title="At the catalog price">{totals.size ? [...totals].map(([currency, amount]) => formatMoney(Math.round(amount), currency)).join(' · ') : '—'}</dd></div>
      </dl>
      <AliasLinks alias={alias} />
    </div>
  );
}

/** Every application's requests to `alias`: its usage and its traces. */
function AliasLinks({ alias }: { alias: string }) {
  const usageLink = `/admin/usage${writeDashboard('', { ...readDashboard(''), split: 'model', filters: { alias: [alias] } })}`;
  const tracesLink = `/admin/traces${writeView('', 'traces', { ...emptyView, search: alias })}`;
  return <p><AppLink to={usageLink} label={`Usage of ${alias}`}>Usage</AppLink> · <AppLink to={tracesLink} label={`Traces of ${alias}`}>Traces</AppLink></p>;
}

/** *Continue in code*: the gateway's endpoint, the key the page holds, and
 * the code that sends the conversation on screen. The code never holds the
 * key: it reads `GATEWAY_API_KEY` (D-025). */
function CodeDialog({ open, onClose, alias, request, stream, heldKey, embeddingInputs: inputs, imageRequest, transcriptionRequest: transcription, speechRequest: speech, voice }: {
  open: boolean;
  onClose: () => void;
  alias: string;
  request: PlaygroundRequest;
  stream: boolean;
  heldKey: string | null;
  /** The texts to embed, in embeddings mode; null for chat. */
  embeddingInputs: string[] | null;
  /** The image generation request, in images mode; null otherwise. */
  imageRequest: ImageGenerationRequest | null;
  /** The transcription request, in transcribe mode; null otherwise. */
  transcriptionRequest: TranscriptionRequest | null;
  /** The speech request, in speech mode; null otherwise. */
  speechRequest: SpeechRequest | null;
  /** The realtime alias and voice, in voice mode; null otherwise. */
  voice: { model: string; voice: string } | null;
}) {
  const [language, setLanguage] = useState<Language>('python');
  const [connectKind, setConnectKind] = useState<ConnectKind>('browser');
  const [style, setStyle] = useState<CodeStyle>('client');
  const [revealed, setRevealed] = useState(false);
  useEffect(() => { if (!open) setRevealed(false); }, [open]);
  // A language without a client says why its code is raw HTTP.
  const embedding = inputs !== null;
  const shownLanguages = embedding ? embeddingLanguages : languages;
  // Embeddings code exists in fewer languages: another one shows as Python.
  const shownLanguage: Language = shownLanguages.some(([value]) => value === language) ? language : 'python';
  const client = voice
    ? hasRealtimeClient(shownLanguage)
    : transcription || speech
    ? hasAudioClient(shownLanguage)
    : imageRequest ? hasImageClient(shownLanguage) : embedding ? shownLanguage === 'python' : hasClient(shownLanguage);
  const code = useMemo(
    () => (voice
      ? clientSecretSnippet(shownLanguage, client ? style : 'client', { model: voice.model, expires_in: SECRET_SECONDS }, location.origin)
      : transcription
      ? transcriptionSnippet(shownLanguage, client ? style : 'client', transcription, location.origin)
      : speech
        ? speechSnippet(shownLanguage, client ? style : 'client', speech, location.origin)
        : imageRequest
          ? imageGenerationSnippet(shownLanguage, client ? style : 'client', imageRequest, location.origin)
          : inputs !== null
            ? embeddingSnippet(shownLanguage, client ? style : 'client', alias, inputs, location.origin)
            : snippet(shownLanguage, client ? style : 'client', request, { baseUrl: location.origin, stream })),
    [shownLanguage, client, style, request, stream, inputs, alias, imageRequest, transcription, speech, voice],
  );
  const connect = voice ? connectSnippet(connectKind, voice.model, voice.voice, location.origin) : null;
  const path = voice ? CLIENT_SECRETS_PATH : transcription ? TRANSCRIPTIONS_PATH : speech ? SPEECH_PATH : imageRequest ? IMAGES_PATH : embedding ? EMBEDDINGS_PATH : stream ? STREAM_PATH : CHAT_PATH;
  const endpoint = `${location.origin}${path}`;
  return (
    <Dialog open={open} onClose={onClose} title={`Call ${alias} in code`} size="lg">
      <div className="playground-code-dialog">
        <div className="playground-code-top">
          <p className="muted">
            {voice
              ? 'Mint a client secret on your server with the key, hand it to the page, and open a session with it. A server can open one with the key itself.'
              : transcription
              ? 'Transcribe this clip with the model from your own code.'
              : speech
                ? 'Speak this text with the model from your own code.'
                : imageRequest
                  ? 'Make these images with the model from your own code.'
                  : embedding ? 'Embed these texts with the model from your own code.' : 'Send this conversation to the model from your own code.'}
          </p>
          <IconButton label="Close" onClick={onClose}><Close /></IconButton>
        </div>
        <div className="playground-code-fields">
          <FormField label="Endpoint" htmlFor="playground-endpoint">
            <div className="playground-field-row">
              <TextInput id="playground-endpoint" readOnly value={endpoint} />
              <CopyButton text={endpoint} label="Copy endpoint" />
            </div>
          </FormField>
          <FormField label="API key" htmlFor="playground-code-key" hint={heldKey ? 'The key this page holds. The code reads it from GATEWAY_API_KEY.' : 'Choose a key on the page, or set GATEWAY_API_KEY to one of your own.'}>
            <div className="playground-field-row">
              {heldKey ? (
                <>
                  <TextInput id="playground-code-key" readOnly type={revealed ? 'text' : 'password'} autoComplete="off" spellCheck={false} value={heldKey} />
                  <IconButton label={revealed ? 'Hide key' : 'Show key'} pressed={revealed} onClick={() => setRevealed(current => !current)}>
                    {revealed ? <ViewOff /> : <View />}
                  </IconButton>
                  <CopyButton text={heldKey} label="Copy API key" />
                </>
              ) : (
                <TextInput id="playground-code-key" readOnly value="GATEWAY_API_KEY" />
              )}
            </div>
          </FormField>
        </div>
        <h3 className="playground-code-heading">{voice ? 'Mint a client secret' : 'Call this model'}</h3>
        <div className="playground-code-block">
          <div className="playground-code-toolbar">
            <label className="playground-inline-select">
              <span>Language</span>
              <Select aria-label="Language" value={shownLanguage} onChange={event => setLanguage(event.target.value as Language)}>
                {shownLanguages.map(([value, label]) => <option key={value} value={value}>{label}</option>)}
              </Select>
            </label>
            <label className="playground-inline-select">
              <span>Client</span>
              <Select aria-label="Client" value={client ? style : 'raw'} disabled={!client} onChange={event => setStyle(event.target.value as CodeStyle)}>
                <option value="client">Gateway client</option>
                <option value="raw">Raw HTTP</option>
              </Select>
            </label>
            <CopyButton text={code.code} label="Copy code" />
          </div>
          {code.note && <Message kind="info">{code.note}</Message>}
          <div className="playground-setup">
            <pre aria-label="Setup"><code>{code.setup}</code></pre>
            <CopyButton text={code.setup} label="Copy setup" />
          </div>
          <div className="playground-snippet">
            <pre aria-label={`${shownLanguages.find(([value]) => value === shownLanguage)?.[1]} ${code.style === 'client' ? 'client' : 'raw HTTP'} code`}>
              <HighlightedCode code={code.code} syntax={code.syntax} />
            </pre>
          </div>
        </div>
        {connect && (
          <>
            <h3 className="playground-code-heading">Open a session</h3>
            <div className="playground-code-block">
              <div className="playground-code-toolbar">
                <label className="playground-inline-select">
                  <span>Session</span>
                  <Select aria-label="Session code" value={connectKind} onChange={event => setConnectKind(event.target.value as ConnectKind)}>
                    {connectKinds.map(([value, label]) => <option key={value} value={value}>{label}</option>)}
                  </Select>
                </label>
                <CopyButton text={connect.code} label="Copy session code" />
              </div>
              <div className="playground-setup">
                <pre aria-label="Session setup"><code>{connect.setup}</code></pre>
                <CopyButton text={connect.setup} label="Copy session setup" />
              </div>
              <div className="playground-snippet">
                <pre aria-label={connectKind === 'browser' ? 'Browser JavaScript session code' : 'Python session code'}>
                  <HighlightedCode code={connect.code} syntax={connect.syntax} />
                </pre>
              </div>
            </div>
          </>
        )}
      </div>
    </Dialog>
  );
}

function PlaygroundFailure({ failure, scope = 'Inference' }: { failure: InferenceError; scope?: 'Inference' | 'Embeddings' }) {
  const what = failure.status === 401
    ? 'The key was refused. It may be revoked, expired, or for another gateway.'
    : failure.status === 403
      ? `The key cannot call this model. It needs the ${scope} scope and access to this alias.`
      : failure.status === 429
        ? 'A rate limit or budget stopped this request. Wait, or check Policies.'
        : failure.status === 0
          ? failure.detail
          : `The request failed: ${failure.detail}`;
  return (
    <Message kind="error" title={what}>
      {failure.code !== 'request_failed' && <span className="problem-ref">Error code: <code>{failure.code}</code></span>}
      {failure.requestId && <> Request id <code>{failure.requestId}</code></>}
    </Message>
  );
}

/** A model picker value: the operation the alias is used for, and the alias. */
const pickerValue = (operation: Mode, alias: string) => `${operation}:${alias}`;
const pickedModel = (value: string): { operation: Mode; alias: string } => {
  const at = value.indexOf(':');
  const operation = value.slice(0, at);
  const modes: Mode[] = ['embeddings', 'images', 'transcription', 'speech', 'realtime'];
  return { operation: modes.find(mode => mode === operation) ?? 'chat', alias: value.slice(at + 1) };
};

/** Shown while the page holds no key: sending creates one. */
function NoKeyYet({ onNeedKey }: { onNeedKey: () => void }) {
  return (
    <p className="muted playground-need-key">
      Sending creates a temporary key for an hour on your own service account.{' '}
      <button type="button" className="inline-action link-button" onClick={onNeedKey}>Use another key</button>
    </p>
  );
}

/** Embeddings mode's right pane: texts in, one vector per line out, with how
 * alike the texts are (cosine similarity) when there are a few. */
function EmbeddingsPane({ model, text, onText, keyForSending, hasKey, keyBusy, onNeedKey }: {
  model: EmbeddingModel;
  text: string;
  onText: (text: string) => void;
  /** The secret to send with, created if the page holds none. */
  keyForSending: () => Promise<string | null>;
  hasKey: boolean;
  keyBusy: boolean;
  onNeedKey: () => void;
}) {
  const [run, setRun] = useState<EmbeddingRun | null>(null);
  const [failure, setFailure] = useState<InferenceError | null>(null);
  const [busy, setBusy] = useState(false);
  const [touched, setTouched] = useState(false);
  const abort = useRef<AbortController | null>(null);
  useEffect(() => () => abort.current?.abort(), []);
  const { inputs, error } = embeddingInputs(text);

  const embed = async () => {
    setTouched(true);
    // `abort.current` claims the pane at once: a second submit, even before
    // `busy` shows, is ignored, and leaving the pane aborts a send still
    // waiting for its key.
    if (error || busy || abort.current) return;
    const controller = new AbortController();
    abort.current = controller;
    setBusy(true);
    setFailure(null);
    try {
      const secret = await keyForSending();
      if (!secret || controller.signal.aborted) return;
      const result = await sendEmbeddings(secret, model.alias, inputs, { signal: controller.signal });
      setRun({ ...result, alias: model.alias, inputs, price: model.price });
      setTouched(false);
    } catch (caught) {
      if (caught instanceof DOMException && caught.name === 'AbortError') return;
      setFailure(caught instanceof InferenceError
        ? caught
        : new InferenceError(0, 'request_failed', caught instanceof Error ? caught.message : 'The request failed.', null));
    } finally {
      if (abort.current === controller) abort.current = null;
      setBusy(false);
    }
  };

  const cost = run ? estimateCost(run.usage, run.price) : null;
  const dimensions = run?.vectors[0]?.length ?? 0;
  const similar = run && run.vectors.length >= 2 && run.vectors.length <= 8;
  return (
    <section className="playground-stage" aria-label="Embeddings" aria-busy={busy}>
      <div className="playground-stage-bar">
        <div className="playground-stage-title"><h3>Embeddings</h3></div>
        <div className="playground-stats" role="group" aria-label={`Requests to ${model.alias}`}><AliasLinks alias={model.alias} /></div>
      </div>
      <div className="playground-lanes">
        <div className="playground-lane playground-reply">
          {!run && !failure ? (
            <div className="playground-empty">
              <p className="playground-empty-title">What do you want to embed?</p>
              <p className="playground-help">Write one text per line. A few texts also show how alike they are.</p>
            </div>
          ) : (
            <div className="playground-turns">
              {failure && <PlaygroundFailure failure={failure} scope="Embeddings" />}
              {run && (
                <div className="playground-embeddings">
                  <p className="playground-embeddings-summary">
                    <strong>{run.alias}</strong>: {run.vectors.length} {run.vectors.length === 1 ? 'vector' : 'vectors'} of {dimensions} dimensions
                    {run.usage ? ` · ${run.usage.input_tokens} tokens` : ' · no usage'}
                    {cost !== null && run.price ? ` · ${formatMoney(Math.round(cost), run.price.currency)}` : ''}
                    {` · ${Math.round(run.totalMs)} ms`}
                    {run.requestId && <> · <code>{run.requestId}</code> <CopyButton text={run.requestId} label="Copy request id" /></>}
                  </p>
                  <div className="table-wrap">
                    <table className="cds--data-table cds--data-table--sm playground-embeddings-table">
                      <thead><tr><th scope="col">#</th><th scope="col">Text</th><th scope="col">Vector</th><th scope="col"><span className="sr-only">Copy</span></th></tr></thead>
                      <tbody>
                        {run.inputs.map((input, index) => {
                          const vector = run.vectors[index] ?? [];
                          return (
                            <tr key={index}>
                              <td>{index + 1}</td>
                              <td className="playground-embeddings-text">{input}</td>
                              <td><code>[{vector.slice(0, 4).map(value => value.toFixed(4)).join(', ')}{vector.length > 4 ? ', …' : ''}]</code></td>
                              <td><CopyButton text={JSON.stringify(vector)} label={`Copy vector ${index + 1}`} /></td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                  {similar && (
                    <>
                      <h3>Similarity</h3>
                      <p className="muted">Cosine similarity of each pair: 1 is the same direction, 0 unrelated.</p>
                      <div className="table-wrap">
                        <table className="cds--data-table cds--data-table--sm playground-similarity" aria-label="Cosine similarity">
                          <thead><tr><th scope="col"><span className="sr-only">Text</span></th>{run.inputs.map((_, index) => <th key={index} scope="col">{index + 1}</th>)}</tr></thead>
                          <tbody>
                            {run.vectors.map((row, at) => (
                              <tr key={at}>
                                <th scope="row">{at + 1}</th>
                                {run.vectors.map((column, index) => {
                                  const value = cosine(row, column);
                                  return <td key={index}>{value === null ? '—' : value.toFixed(3)}</td>;
                                })}
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    </>
                  )}
                  <p className="muted">The ledger settles the actual charge.</p>
                </div>
              )}
            </div>
          )}
          <p className="sr-only" role="status">{busy ? `Waiting for ${model.alias}.` : ''}</p>
        </div>
      </div>
      <form className="playground-composer" noValidate onSubmit={event => { event.preventDefault(); void embed(); }}>
        <TextArea
          id="playground-embed-input"
          aria-label="Texts to embed, one per line"
          placeholder="One text per line…"
          rows={4}
          value={text}
          maxLength={1048576}
          onChange={event => onText(event.target.value)}
        />
        {touched && error && <div className="field-error"><span role="alert">{error}</span></div>}
        <div className="playground-composer-bar">
          <div className="playground-composer-notes">
            <p className="playground-help">Each line is one input, sent in a single request.</p>
            {!hasKey && <NoKeyYet onNeedKey={onNeedKey} />}
          </div>
          {busy
            ? <CarbonButton type="button" kind="secondary" size="md" renderIcon={StopFilled} onClick={() => abort.current?.abort()}>Stop</CarbonButton>
            : <CarbonButton type="submit" kind="primary" size="md" renderIcon={SendFilled} disabled={keyBusy}>Embed</CarbonButton>}
        </div>
      </form>
    </section>
  );
}

/** Images mode's right pane: a prompt in, the images made out, each with a
 * download link, the prompt the model drew from where it rewrote it, and the
 * usage and cost. */
function ImagesPane({ model, prompt, onPrompt, request, error, keyForSending, hasKey, keyBusy, onNeedKey }: {
  model: ImageGenerationModel;
  prompt: string;
  onPrompt: (prompt: string) => void;
  /** What the form sends, and why it cannot be sent if it cannot. */
  request: ImageGenerationRequest;
  error?: string;
  /** The secret to send with, created if the page holds none. */
  keyForSending: () => Promise<string | null>;
  hasKey: boolean;
  keyBusy: boolean;
  onNeedKey: () => void;
}) {
  const [run, setRun] = useState<ImageRun | null>(null);
  const [failure, setFailure] = useState<InferenceError | null>(null);
  const [busy, setBusy] = useState(false);
  const [touched, setTouched] = useState(false);
  const abort = useRef<AbortController | null>(null);
  useEffect(() => () => abort.current?.abort(), []);

  const generate = async () => {
    setTouched(true);
    // As in embeddings: `abort.current` claims the pane at once.
    if (error || busy || abort.current) return;
    const controller = new AbortController();
    abort.current = controller;
    setBusy(true);
    setFailure(null);
    const sent = request;
    try {
      const secret = await keyForSending();
      if (!secret || controller.signal.aborted) return;
      const result = await sendImageGeneration(secret, sent, { signal: controller.signal });
      // The option it took: the one named, else the alias's default.
      const option = sent.size !== undefined
        ? model.options.find(item => item.size === sent.size && item.quality === sent.quality)
        : model.options[0];
      setRun({ ...result, alias: model.alias, prompt: sent.prompt, cost: imageGenerationCost(result.usage, model.price, option), currency: model.price?.currency ?? null });
      setTouched(false);
    } catch (caught) {
      if (caught instanceof DOMException && caught.name === 'AbortError') return;
      setFailure(caught instanceof InferenceError
        ? caught
        : new InferenceError(0, 'request_failed', caught instanceof Error ? caught.message : 'The request failed.', null));
    } finally {
      if (abort.current === controller) abort.current = null;
      setBusy(false);
    }
  };

  const tracesLink = run ? `/admin/traces${writeView('', 'traces', { ...emptyView, search: run.requestId ?? run.alias })}` : '';
  return (
    <section className="playground-stage" aria-label="Images" aria-busy={busy}>
      <div className="playground-stage-bar">
        <div className="playground-stage-title"><h3>Images</h3></div>
        <div className="playground-stats" role="group" aria-label={`Requests to ${model.alias}`}><AliasLinks alias={model.alias} /></div>
      </div>
      <div className="playground-lanes">
        <div className="playground-lane playground-reply">
          {!run && !failure ? (
            <div className="playground-empty">
              <p className="playground-empty-title">What do you want to make?</p>
              <p className="playground-help">Describe the image. Size, quality, count and format are under Parameters.</p>
            </div>
          ) : (
            <div className="playground-turns">
              {failure && <PlaygroundFailure failure={failure} />}
              {run && (
                <div className="playground-embeddings">
                  <p className="playground-embeddings-summary">
                    <strong>{run.alias}</strong>: {run.images.length} {run.images.length === 1 ? 'image' : 'images'}
                    {run.usage
                      ? ` · ${run.usage.input_tokens} in · ${run.usage.output_tokens} out${run.usage.images !== undefined ? ` · ${run.usage.images} charged` : ''}`
                      : ' · no usage'}
                    {run.cost !== null && run.currency ? ` · ${formatMoney(Math.round(run.cost), run.currency)}` : ''}
                    {` · ${Math.round(run.totalMs)} ms`}
                    {run.requestId && <> · <code>{run.requestId}</code> <CopyButton text={run.requestId} label="Copy request id" /></>}
                    {' · '}<AppLink to={tracesLink} className="cds--link">Trace</AppLink>
                  </p>
                  <ul className="playground-generated" aria-label="Images made">
                    {run.images.map((image, index) => (
                      <li key={index}>
                        <img src={image.dataUrl} alt={`Image ${index + 1} for: ${run.prompt}`} />
                        <a className="cds--link" href={image.dataUrl} download={imageFileName(index, image.mediaType)}>
                          {`Download ${imageFileName(index, image.mediaType)} (${formatBytes(image.bytes)})`}
                        </a>
                        {image.revisedPrompt && <p className="playground-revised"><strong>Revised prompt:</strong> {image.revisedPrompt}</p>}
                      </li>
                    ))}
                  </ul>
                  <p className="muted">The ledger settles the actual charge.</p>
                </div>
              )}
            </div>
          )}
          <p className="sr-only" role="status">{busy ? `Waiting for ${model.alias}.` : ''}</p>
        </div>
      </div>
      <form className="playground-composer" noValidate onSubmit={event => { event.preventDefault(); void generate(); }}>
        <TextArea
          id="playground-image-prompt"
          aria-label="Prompt"
          placeholder="A lighthouse at dusk, watercolour…"
          rows={3}
          value={prompt}
          maxLength={MAX_IMAGE_PROMPT}
          onChange={event => onPrompt(event.target.value)}
          onKeyDown={event => {
            if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              event.currentTarget.form?.requestSubmit();
            }
          }}
        />
        {touched && error && <div className="field-error"><span role="alert">{error}</span></div>}
        <div className="playground-composer-bar">
          <div className="playground-composer-notes">
            <p className="playground-help">Enter makes the images, Shift+Enter adds a line. AI-generated content may be incorrect.</p>
            {!hasKey && <NoKeyYet onNeedKey={onNeedKey} />}
          </div>
          {busy
            ? <CarbonButton type="button" kind="secondary" size="md" renderIcon={StopFilled} onClick={() => abort.current?.abort()}>Stop</CarbonButton>
            : <CarbonButton type="submit" kind="primary" size="md" renderIcon={SendFilled} disabled={keyBusy}>Generate</CarbonButton>}
        </div>
      </form>
    </section>
  );
}

/** A clip chosen or recorded to transcribe (D-038): its bytes, the format
 * they are in, and an object URL to play it, where the browser makes one. */
type PickedClip = { blob: Blob; name: string; format: TranscriptionFormat; bytes: number; url: string | null };

/** An object URL for `blob`, or null where the browser makes none. */
function objectUrl(blob: Blob): string | null {
  return typeof URL.createObjectURL === 'function' ? URL.createObjectURL(blob) : null;
}

/** Lets go of an object URL. */
function revokeUrl(url: string | null) {
  if (url && typeof URL.revokeObjectURL === 'function') URL.revokeObjectURL(url);
}

/** The clip `blob` is, ready to transcribe, or why it cannot be. */
export async function pickClip(blob: Blob, name: string): Promise<{ clip: PickedClip } | { problem: string }> {
  if (blob.size > MAX_TRANSCRIPTION_BYTES) return { problem: `${name} is ${formatBytes(blob.size)}; a clip may be at most ${formatBytes(MAX_TRANSCRIPTION_BYTES)}.` };
  let head: Uint8Array;
  try {
    head = new Uint8Array(await blob.slice(0, 16).arrayBuffer());
  } catch {
    return { problem: `${name} could not be read.` };
  }
  const format = sniffTranscriptionFormat(head);
  if (!format) return { problem: `${name} is not WAV, MP3, FLAC, Ogg, MP4 (M4A) or WebM audio.` };
  if (blob.size === 0) return { problem: `${name} is empty.` };
  return { clip: { blob, name, format, bytes: blob.size, url: objectUrl(blob) } };
}

/** A transcript, with what was transcribed and what it cost. */
type TranscriptRun = { text: string; usage: Usage | null; requestId: string | null; totalMs: number; alias: string; clip: string; cost: number | null; currency: string | null };

/** What a reply's usage counted, in a line (D-038): seconds or characters
 * where the model is priced by them, and tokens, audio tokens apart. */
export function audioUsageText(usage: Usage | null): string {
  if (!usage) return 'no usage';
  const parts = [
    ...(usage.audio_seconds !== undefined ? [`${usage.audio_seconds} s of audio`] : []),
    ...(usage.characters !== undefined ? [`${usage.characters} characters`] : []),
  ];
  if (usage.input_tokens || usage.output_tokens || !parts.length) {
    parts.push(`${usage.input_tokens} in · ${usage.output_tokens} out`);
    if (usage.audio_input_tokens) parts.push(`${usage.audio_input_tokens} audio in`);
    if (usage.audio_output_tokens) parts.push(`${usage.audio_output_tokens} audio out`);
  }
  return parts.join(' · ');
}

/** The trace link of a reply. */
const traceLink = (requestId: string | null, alias: string) => `/admin/traces${writeView('', 'traces', { ...emptyView, search: requestId ?? alias })}`;

/** Turns a caught error into the failure to show, or null when the send
 * was stopped. */
function failureOf(caught: unknown): InferenceError | null {
  if (caught instanceof DOMException && caught.name === 'AbortError') return null;
  return caught instanceof InferenceError
    ? caught
    : new InferenceError(0, 'request_failed', caught instanceof Error ? caught.message : 'The request failed.', null);
}

/** Transcribe mode's right pane (D-038): a clip in, chosen or recorded, with
 * a player; the transcript out, with its usage and cost. */
function TranscribePane({ model, clip, onClip, request, error, keyForSending, hasKey, keyBusy, onNeedKey }: {
  model: AudioModel;
  clip: PickedClip | null;
  onClip: (clip: PickedClip | null) => void;
  /** What the form sends, and why it cannot be sent if it cannot. */
  request: TranscriptionRequest;
  error?: string;
  /** The secret to send with, created if the page holds none. */
  keyForSending: () => Promise<string | null>;
  hasKey: boolean;
  keyBusy: boolean;
  onNeedKey: () => void;
}) {
  const [run, setRun] = useState<TranscriptRun | null>(null);
  const [failure, setFailure] = useState<InferenceError | null>(null);
  const [busy, setBusy] = useState(false);
  const [touched, setTouched] = useState(false);
  const [clipProblem, setClipProblem] = useState<string | null>(null);
  const [recording, setRecording] = useState(false);
  const abort = useRef<AbortController | null>(null);
  const recorder = useRef<MediaRecorder | null>(null);
  /** Whether a recording is waiting for the microphone. */
  const requesting = useRef(false);
  const input = useRef<HTMLInputElement>(null);
  /** Bumped by each pick: a read that a later pick overtook is dropped. */
  const picks = useRef(0);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      abort.current?.abort();
      recorder.current?.stop();
    };
  }, []);
  const canRecord = typeof MediaRecorder !== 'undefined' && typeof navigator !== 'undefined' && Boolean(navigator.mediaDevices?.getUserMedia);

  const pick = async (blob: Blob, name: string) => {
    const pickNumber = ++picks.current;
    const read = await pickClip(blob, name);
    if (!mounted.current || pickNumber !== picks.current) {
      if ('clip' in read) revokeUrl(read.clip.url);
      return;
    }
    if ('problem' in read) {
      setClipProblem(read.problem);
      return;
    }
    setClipProblem(null);
    onClip(read.clip);
  };

  const record = async () => {
    if (recording) {
      recorder.current?.stop();
      return;
    }
    // One attempt at a time: a second click while the browser asks for the
    // microphone does nothing, so no second stream is opened.
    if (requesting.current) return;
    requesting.current = true;
    setClipProblem(null);
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch {
      requesting.current = false;
      if (mounted.current) setClipProblem('The browser did not allow the microphone.');
      return;
    }
    requesting.current = false;
    if (!mounted.current) {
      stream.getTracks().forEach(track => track.stop());
      return;
    }
    const media = new MediaRecorder(stream);
    const chunks: Blob[] = [];
    media.ondataavailable = event => { if (event.data.size) chunks.push(event.data); };
    media.onstop = () => {
      stream.getTracks().forEach(track => track.stop());
      recorder.current = null;
      if (!mounted.current) return;
      setRecording(false);
      void pick(new Blob(chunks, { type: media.mimeType }), 'Recording');
    };
    recorder.current = media;
    media.start();
    setRecording(true);
  };

  const transcribe = async () => {
    setTouched(true);
    // As in embeddings: `abort.current` claims the pane at once.
    if (error || !clip || busy || abort.current) return;
    const controller = new AbortController();
    abort.current = controller;
    setBusy(true);
    setFailure(null);
    const sent = request;
    try {
      const secret = await keyForSending();
      if (!secret || controller.signal.aborted) return;
      const result = await sendTranscription(secret, sent, clip.blob, { signal: controller.signal });
      setRun({ ...result, alias: model.alias, clip: clip.name, cost: estimateCost(result.usage, model.price), currency: model.price?.currency ?? null });
      setTouched(false);
    } catch (caught) {
      const shown = failureOf(caught);
      if (shown) setFailure(shown);
    } finally {
      if (abort.current === controller) abort.current = null;
      setBusy(false);
    }
  };

  return (
    <section className="playground-stage" aria-label="Transcription" aria-busy={busy}>
      <div className="playground-stage-bar">
        <div className="playground-stage-title"><h3>Transcription</h3></div>
        <div className="playground-stats" role="group" aria-label={`Requests to ${model.alias}`}><AliasLinks alias={model.alias} /></div>
      </div>
      <div className="playground-lanes">
        <div className="playground-lane playground-reply">
          {!run && !failure ? (
            <div className="playground-empty">
              <p className="playground-empty-title">What do you want to transcribe?</p>
              <p className="playground-help">Choose a clip (WAV, MP3, FLAC, Ogg, M4A or WebM, at most 25 MB){canRecord ? ' or record one' : ''}. Language and a prompt are under Parameters.</p>
            </div>
          ) : (
            <div className="playground-turns">
              {failure && <PlaygroundFailure failure={failure} />}
              {run && (
                <div className="playground-embeddings">
                  <p className="playground-embeddings-summary">
                    <strong>{run.alias}</strong>: {run.clip}
                    {` · ${audioUsageText(run.usage)}`}
                    {run.cost !== null && run.currency ? ` · ${formatMoney(Math.round(run.cost), run.currency)}` : ''}
                    {` · ${Math.round(run.totalMs)} ms`}
                    {run.requestId && <> · <code>{run.requestId}</code> <CopyButton text={run.requestId} label="Copy request id" /></>}
                    {' · '}<AppLink to={traceLink(run.requestId, run.alias)} className="cds--link">Trace</AppLink>
                  </p>
                  <div className="playground-turn playground-turn-assistant">
                    <span className="playground-turn-role">Transcript <CopyButton text={run.text} label="Copy transcript" /></span>
                    <div className="playground-output">{run.text || '(no speech heard)'}</div>
                  </div>
                  <p className="muted">The ledger settles the actual charge.</p>
                </div>
              )}
            </div>
          )}
          <p className="sr-only" role="status">{busy ? `Waiting for ${model.alias}.` : recording ? 'Recording.' : ''}</p>
        </div>
      </div>
      <form className="playground-composer" noValidate onSubmit={event => { event.preventDefault(); void transcribe(); }}>
        {clip && (
          <div className="playground-attachments">
            <ul className="playground-clips" aria-label="Clip to transcribe">
              <li className="playground-clip">
                {clip.url && <audio controls preload="metadata" src={clip.url} aria-label={clip.name} />}
                <span className="playground-help">{`${clip.name} · ${clip.format.toUpperCase()} · ${formatBytes(clip.bytes)}`}</span>
                <button type="button" className="playground-image-remove" aria-label={`Remove ${clip.name}`} title={`Remove ${clip.name}`} onClick={() => onClip(null)}>
                  <Close aria-hidden="true" />
                </button>
              </li>
            </ul>
          </div>
        )}
        {clipProblem && <div className="field-error"><span role="alert">{clipProblem}</span></div>}
        {touched && error && <div className="field-error"><span role="alert">{error}</span></div>}
        <input
          ref={input}
          type="file"
          accept="audio/*,.wav,.mp3,.flac,.ogg,.oga,.m4a,.mp4,.webm"
          hidden
          data-testid="playground-transcribe-input"
          onChange={event => {
            const file = event.target.files?.[0];
            // The same file can be chosen again after it is removed.
            event.target.value = '';
            if (file) void pick(file, file.name || 'Audio');
          }}
        />
        <div className="playground-composer-bar">
          <div className="playground-composer-notes">
            <p className="playground-help">The clip is sent as it is; the gateway reads its format from its bytes. AI-generated content may be incorrect.</p>
            {!hasKey && <NoKeyYet onNeedKey={onNeedKey} />}
          </div>
          <div className="playground-composer-actions">
            <Button type="button" variant="ghost" disabled={recording} onClick={() => input.current?.click()}>{clip ? 'Choose another clip' : 'Choose a clip'}</Button>
            {canRecord && <Button type="button" variant="ghost" onClick={() => void record()}>{recording ? 'Stop recording' : 'Record'}</Button>}
            {busy
              ? <CarbonButton type="button" kind="secondary" size="md" renderIcon={StopFilled} onClick={() => abort.current?.abort()}>Stop</CarbonButton>
              : <CarbonButton type="submit" kind="primary" size="md" renderIcon={SendFilled} disabled={keyBusy || recording}>Transcribe</CarbonButton>}
          </div>
        </div>
      </form>
    </section>
  );
}

/** Speech made, with what was asked and what it cost. */
type SpeechRun = { url: string | null; mediaType: string; bytes: number; fileName: string; usage: Usage | null; requestId: string | null; totalMs: number; alias: string; cost: number | null; currency: string | null };

/** Speech mode's right pane (D-038): text in; a player, a download link and
 * the usage the response's headers report out. */
function SpeechPane({ model, input, onInput, request, error, keyForSending, hasKey, keyBusy, onNeedKey }: {
  model: AudioModel;
  input: string;
  onInput: (input: string) => void;
  /** What the form sends, and why it cannot be sent if it cannot. */
  request: SpeechRequest;
  error?: string;
  /** The secret to send with, created if the page holds none. */
  keyForSending: () => Promise<string | null>;
  hasKey: boolean;
  keyBusy: boolean;
  onNeedKey: () => void;
}) {
  const [run, setRun] = useState<SpeechRun | null>(null);
  const [failure, setFailure] = useState<InferenceError | null>(null);
  const [busy, setBusy] = useState(false);
  const [touched, setTouched] = useState(false);
  const abort = useRef<AbortController | null>(null);
  useEffect(() => () => abort.current?.abort(), []);
  // Speech replaced or left behind lets go of its object URL.
  useEffect(() => () => { if (run) revokeUrl(run.url); }, [run]);

  const speak = async () => {
    setTouched(true);
    // As in embeddings: `abort.current` claims the pane at once.
    if (error || busy || abort.current) return;
    const controller = new AbortController();
    abort.current = controller;
    setBusy(true);
    setFailure(null);
    const sent = request;
    try {
      const secret = await keyForSending();
      if (!secret || controller.signal.aborted) return;
      const result = await sendSpeech(secret, sent, { signal: controller.signal });
      setRun({
        url: objectUrl(result.audio),
        mediaType: result.mediaType,
        bytes: result.bytes,
        fileName: speechFileName(sent.response_format ?? 'mp3'),
        usage: result.usage,
        requestId: result.requestId,
        totalMs: result.totalMs,
        alias: model.alias,
        cost: estimateCost(result.usage, model.price),
        currency: model.price?.currency ?? null,
      });
      setTouched(false);
    } catch (caught) {
      const shown = failureOf(caught);
      if (shown) setFailure(shown);
    } finally {
      if (abort.current === controller) abort.current = null;
      setBusy(false);
    }
  };

  return (
    <section className="playground-stage" aria-label="Speech" aria-busy={busy}>
      <div className="playground-stage-bar">
        <div className="playground-stage-title"><h3>Speech</h3></div>
        <div className="playground-stats" role="group" aria-label={`Requests to ${model.alias}`}><AliasLinks alias={model.alias} /></div>
      </div>
      <div className="playground-lanes">
        <div className="playground-lane playground-reply">
          {!run && !failure ? (
            <div className="playground-empty">
              <p className="playground-empty-title">What should the model say?</p>
              <p className="playground-help">Write the text. Voice, format, speed and instructions are under Parameters.</p>
            </div>
          ) : (
            <div className="playground-turns">
              {failure && <PlaygroundFailure failure={failure} />}
              {run && (
                <div className="playground-embeddings">
                  <p className="playground-embeddings-summary">
                    <strong>{run.alias}</strong>: {formatBytes(run.bytes)} of {run.mediaType}
                    {` · ${audioUsageText(run.usage)}`}
                    {run.cost !== null && run.currency ? ` · ${formatMoney(Math.round(run.cost), run.currency)}` : ''}
                    {` · ${Math.round(run.totalMs)} ms`}
                    {run.requestId && <> · <code>{run.requestId}</code> <CopyButton text={run.requestId} label="Copy request id" /></>}
                    {' · '}<AppLink to={traceLink(run.requestId, run.alias)} className="cds--link">Trace</AppLink>
                  </p>
                  {run.url && (
                    <div className="playground-speech">
                      {run.mediaType !== 'audio/pcm' && <audio controls src={run.url} aria-label="Speech made" />}
                      <a className="cds--link" href={run.url} download={run.fileName}>{`Download ${run.fileName} (${formatBytes(run.bytes)})`}</a>
                    </div>
                  )}
                  {run.mediaType === 'audio/pcm' && <p className="playground-help">PCM is raw 24 kHz 16-bit samples with no header, so the browser cannot play it; download it instead.</p>}
                  <p className="muted">The ledger settles the actual charge.</p>
                </div>
              )}
            </div>
          )}
          <p className="sr-only" role="status">{busy ? `Waiting for ${model.alias}.` : ''}</p>
        </div>
      </div>
      <form className="playground-composer" noValidate onSubmit={event => { event.preventDefault(); void speak(); }}>
        <TextArea
          id="playground-speech-input"
          aria-label="Text to speak"
          placeholder="Hello! Thanks for calling…"
          rows={3}
          value={input}
          maxLength={MAX_SPEECH_INPUT * 2}
          onChange={event => onInput(event.target.value)}
          onKeyDown={event => {
            if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              event.currentTarget.form?.requestSubmit();
            }
          }}
        />
        {touched && error && <div className="field-error"><span role="alert">{error}</span></div>}
        <div className="playground-composer-bar">
          <div className="playground-composer-notes">
            <p className="playground-help">Enter speaks, Shift+Enter adds a line. AI-generated audio may be incorrect.</p>
            {!hasKey && <NoKeyYet onNeedKey={onNeedKey} />}
          </div>
          {busy
            ? <CarbonButton type="button" kind="secondary" size="md" renderIcon={StopFilled} onClick={() => abort.current?.abort()}>Stop</CarbonButton>
            : <CarbonButton type="submit" kind="primary" size="md" renderIcon={SendFilled} disabled={keyBusy}>Speak</CarbonButton>}
        </div>
      </form>
    </section>
  );
}

/** Voice mode's right pane (D-039): a realtime session, opened with a
 * client secret minted with the page's key, as a browser would. The
 * microphone streams to the model, which answers aloud; what both sides
 * say is transcribed, with each response's usage. Text can be typed
 * instead, to try a model without a microphone. Stop, New chat and leaving
 * the page close the session and let go of the microphone. `deps` replaces
 * the browser's WebSocket, fetch and Web Audio in tests. */
export function VoicePane({ model, settings, mic, keyForSending, hasKey, keyBusy, onNeedKey, deps }: {
  model: RealtimeModel;
  settings: VoiceSettings;
  mic: boolean;
  /** The secret to mint with, created if the page holds none. */
  keyForSending: () => Promise<string | null>;
  hasKey: boolean;
  keyBusy: boolean;
  onNeedKey: () => void;
  deps?: RealtimeDeps;
}) {
  const [snapshot, setSnapshot] = useState<VoiceSnapshot>(emptySnapshot);
  const [draft, setDraft] = useState('');
  const [muted, setMuted] = useState(false);
  const session = useRef<RealtimeSession | null>(null);
  // Leaving the page (or another model) ends the session.
  useEffect(() => () => {
    session.current?.dispose();
    session.current = null;
  }, []);
  const { state } = snapshot;
  const active = state === 'minting' || state === 'connecting' || state === 'open' || state === 'closing';

  const start = () => {
    if (active) return;
    session.current?.dispose();
    const next = new RealtimeSession(deps ?? browserDeps(), { alias: model.alias, price: model.price }, { voice: settings.voice, instructions: settings.instructions, transcribe: settings.transcribe }, setSnapshot);
    session.current = next;
    setMuted(false);
    // In the click: the browser lets the session's audio play.
    void next.start(keyForSending(), { mic });
  };
  const newChat = () => {
    session.current?.dispose();
    session.current = null;
    setSnapshot(emptySnapshot());
    setDraft('');
    setMuted(false);
  };
  const say = () => {
    if (session.current?.sendText(draft)) setDraft('');
  };
  const totals = sessionTotals(snapshot.responses);
  const currency = model.price?.currency ?? null;
  const status = state === 'minting'
    ? 'Making a client secret…'
    : state === 'connecting'
      ? 'Opening the session…'
      : state === 'open'
        ? snapshot.mic === 'on' ? (snapshot.speaking ? 'Hearing you…' : 'Listening. Talk, or type below.') : snapshot.mic === 'muted' ? 'Muted. Type below, or unmute.' : snapshot.mic === 'starting' ? 'Asking for the microphone…' : 'Open. Type below.'
        : state === 'closing' ? 'Closing…' : '';
  const empty = snapshot.transcript.length === 0 && snapshot.responses.length === 0 && snapshot.errors.length === 0 && !snapshot.failure && !snapshot.closed;

  return (
    <section className="playground-stage" aria-label="Voice" aria-busy={state === 'minting' || state === 'connecting'}>
      <div className="playground-stage-bar">
        <div className="playground-stage-title"><h3>Voice</h3>{status && <span className="playground-help">{status}</span>}</div>
        <div className="playground-stats" role="group" aria-label={`Requests to ${model.alias}`}>
          {snapshot.responses.length > 0 && (
            <p>
              {`${snapshot.responses.length === 1 ? '1 response' : `${snapshot.responses.length} responses`} · ${totals.input} in · ${totals.output} out`}
              {totals.cost !== null && currency ? ` · ${formatMoney(Math.round(totals.cost), currency)}` : ''}
            </p>
          )}
          <AliasLinks alias={model.alias} />
        </div>
        <div className="playground-stage-actions">
          <CarbonButton type="button" kind="ghost" size="md" renderIcon={Renew} onClick={newChat}>New chat</CarbonButton>
        </div>
      </div>
      <div className="playground-lanes">
        <div className="playground-lane playground-reply">
          {empty ? (
            <div className="playground-empty">
              <p className="playground-empty-title">Talk to {model.alias}</p>
              <p className="playground-help">
                Start a session{mic ? ' and talk: the model answers aloud when you pause' : ', then type'}. Each response is held against budgets before it starts and charged what it reports.
                Voice, instructions and the microphone are under Parameters.
              </p>
            </div>
          ) : (
            <div className="playground-turns">
              {snapshot.failure && <PlaygroundFailure failure={snapshot.failure} />}
              {snapshot.transcript.map(line => (
                <div key={line.key} className={`playground-turn playground-turn-${line.role}`}>
                  <span className="playground-turn-role">{line.role === 'user' ? (line.typed ? 'You (typed)' : 'You') : 'Assistant'}</span>
                  <div className="playground-output">
                    {line.text || (line.role === 'user' ? (settings.transcribe ? '…' : '(speech; not transcribed)') : '…')}
                  </div>
                </div>
              ))}
              {snapshot.responses.length > 0 && (
                <ul className="playground-meta-list" aria-label="Responses">
                  {snapshot.responses.map(response => (
                    <li key={response.id}>
                      {`Response ${response.index + 1} · ${response.status ?? 'no status'} · ${audioUsageText(response.usage)}`}
                      {response.cost !== null && currency ? ` · ${formatMoney(Math.round(response.cost), currency)}` : ''}
                    </li>
                  ))}
                </ul>
              )}
              {snapshot.errors.map(error => (
                <Message key={error.key} kind="error" title={error.text}>
                  {error.code && <span className="problem-ref">Error code: <code>{error.code}</code></span>}
                </Message>
              ))}
              {snapshot.mic === 'denied' && <Message kind="warning" title="The browser did not allow the microphone.">Type to the model instead, or allow the microphone and start again.</Message>}
              {snapshot.closed && (
                <Message kind={snapshot.closed.code === 1000 || snapshot.closed.byUser ? 'info' : snapshot.closed.code === 1008 ? 'warning' : 'error'} title={snapshot.closed.text}>
                  {!snapshot.closed.byUser && snapshot.closed.code !== 1000 && <span className="problem-ref">Close code <code>{snapshot.closed.code}</code>{snapshot.closed.reason && <> · <code>{snapshot.closed.reason}</code></>}</span>}
                </Message>
              )}
              {snapshot.responses.length > 0 && <p className="muted">Estimated at the catalog price; the ledger settles the actual charge. Each response has its own trace.</p>}
            </div>
          )}
          <p className="sr-only" role="status">{status}</p>
        </div>
      </div>
      <form className="playground-composer" noValidate onSubmit={event => { event.preventDefault(); say(); }}>
        <TextArea
          id="playground-voice-text"
          aria-label="Message"
          placeholder={state === 'open' ? 'Type to the model…' : 'Start a session to type to the model'}
          rows={2}
          value={draft}
          maxLength={16384}
          disabled={state !== 'open'}
          onChange={event => setDraft(event.target.value)}
          onKeyDown={event => {
            if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              event.currentTarget.form?.requestSubmit();
            }
          }}
        />
        <div className="playground-composer-bar">
          <div className="playground-composer-notes">
            <p className="playground-help">Enter sends typed text, which the model answers aloud. Audio is never kept; traces keep transcripts. AI-generated content may be incorrect.</p>
            {!hasKey && <NoKeyYet onNeedKey={onNeedKey} />}
          </div>
          <div className="playground-composer-actions">
            {state === 'open' && (
              <Button type="submit" variant="ghost" disabled={!draft.trim()}>Send text</Button>
            )}
            {state === 'open' && (snapshot.mic === 'on' || snapshot.mic === 'muted') && (
              <Button type="button" variant="ghost" onClick={() => { const next = !muted; setMuted(next); session.current?.setMuted(next); }}>{muted ? 'Unmute' : 'Mute'}</Button>
            )}
            {active
              ? <CarbonButton type="button" kind="secondary" size="md" renderIcon={StopFilled} disabled={state === 'closing'} onClick={() => session.current?.stop()}>Stop</CarbonButton>
              : <CarbonButton type="button" kind="primary" size="md" renderIcon={SendFilled} disabled={keyBusy} onClick={start}>{snapshot.closed || snapshot.failure ? 'Start again' : 'Start session'}</CarbonButton>}
          </div>
        </div>
      </form>
    </section>
  );
}
