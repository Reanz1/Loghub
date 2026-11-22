/**
 * The API page's reference: reads the hub's OpenAPI document
 * (`/api/v1/openapi.json`) into groups of operations by tag, and the pure
 * helpers behind "Try it": the request URL from the filled-in parameters, a
 * server-sent events parser and pretty-printing of the response body.
 *
 * Everything here returns plain strings for text interpolation; nothing is
 * ever rendered as HTML.
 */

export interface Schema {
  $ref?: string;
  type?: string | string[];
  format?: string;
  items?: Schema;
  oneOf?: Schema[];
  anyOf?: Schema[];
  properties?: Record<string, Schema>;
  required?: string[];
  description?: string;
  minimum?: number;
  maximum?: number;
  example?: unknown;
}

interface Content {
  [mediaType: string]: { schema?: Schema };
}

export interface RawParam {
  name: string;
  in: 'path' | 'query' | 'header' | 'cookie';
  description?: string;
  required?: boolean;
  schema?: Schema;
}

interface RawOperation {
  tags?: string[];
  summary?: string;
  description?: string;
  operationId?: string;
  parameters?: RawParam[];
  requestBody?: { content?: Content; required?: boolean };
  responses?: Record<string, { description?: string; content?: Content }>;
  'x-scope'?: string;
}

export interface OpenApiDoc {
  openapi: string;
  info: { title: string; version: string; description?: string };
  tags?: { name: string; description?: string }[];
  paths: Record<string, Partial<Record<string, RawOperation>>>;
  components?: { schemas?: Record<string, Schema> };
}

export interface Param {
  name: string;
  in: RawParam['in'];
  required: boolean;
  type: string;
  description: string;
}

export interface ResponseInfo {
  status: string;
  description: string;
  /** Schema name or type, '' when the response has no body. */
  schema: string;
  /** Media type, '' when the response has no body. */
  type: string;
}

export interface Operation {
  id: string;
  method: string;
  path: string;
  summary: string;
  description: string;
  /** `x-scope`: the scope a token needs, or `session` for browser-only operations. */
  scope: string | null;
  params: Param[];
  responses: ResponseInfo[];
  /** Request body schema name, '' when there is none. */
  body: string;
  /** The response is a server-sent event stream. */
  stream: boolean;
}

export interface OperationGroup {
  tag: string;
  description: string;
  ops: Operation[];
}

const METHODS = ['get', 'post', 'put', 'patch', 'delete'];

const refName = (ref: string) => ref.slice(ref.lastIndexOf('/') + 1);

/** A short type label: `Peak`, `Peak | null`, `string[]`, `integer 1..60`. */
export function schemaLabel(s: Schema | undefined): string {
  if (!s) return '';
  if (s.$ref) return refName(s.$ref);
  const union = s.oneOf ?? s.anyOf;
  if (union) return union.map(schemaLabel).join(' | ');
  if (s.type === 'array') return `${schemaLabel(s.items) || 'any'}[]`;
  const base = Array.isArray(s.type) ? s.type.join(' | ') : (s.type ?? 'any');
  if (s.minimum !== undefined && s.maximum !== undefined) return `${base} ${s.minimum}..${s.maximum}`;
  return base;
}

export interface SchemaRow {
  name: string;
  type: string;
  required: boolean;
  description: string;
}

/** The properties of an object schema, required ones first, each in declared order. */
export function schemaRows(s: Schema): SchemaRow[] {
  const req = new Set(s.required ?? []);
  const rows = Object.entries(s.properties ?? {}).map(([name, p]) => ({
    name,
    type: schemaLabel(p),
    required: req.has(name),
    description: p.description ?? '',
  }));
  return [...rows.filter((r) => r.required), ...rows.filter((r) => !r.required)];
}

function firstContent(c: Content | undefined): { type: string; schema: string } {
  const [type, v] = Object.entries(c ?? {})[0] ?? ['', undefined];
  return { type, schema: v ? schemaLabel(v.schema) : '' };
}

/** The operations grouped by tag, in the document's tag order; tags it does not list come last. */
export function groupOperations(doc: OpenApiDoc): OperationGroup[] {
  const groups = new Map<string, OperationGroup>();
  for (const t of doc.tags ?? []) groups.set(t.name, { tag: t.name, description: t.description ?? '', ops: [] });
  const paths = Object.keys(doc.paths).sort();
  for (const path of paths) {
    const item = doc.paths[path];
    for (const m of METHODS) {
      const op = item[m];
      if (!op) continue;
      const tag = op.tags?.[0] ?? 'other';
      if (!groups.has(tag)) groups.set(tag, { tag, description: '', ops: [] });
      const responses = Object.entries(op.responses ?? {}).map(([status, r]) => ({
        status,
        description: r.description ?? '',
        ...firstContent(r.content),
      }));
      groups.get(tag)!.ops.push({
        id: op.operationId ?? `${m}-${path}`,
        method: m.toUpperCase(),
        path,
        summary: op.summary ?? '',
        description: op.description ?? '',
        scope: op['x-scope'] ?? null,
        params: (op.parameters ?? []).map((p) => ({
          name: p.name,
          in: p.in,
          required: !!p.required,
          type: schemaLabel(p.schema),
          description: p.description ?? '',
        })),
        responses,
        body: firstContent(op.requestBody?.content).schema,
        stream: responses.some((r) => r.type === 'text/event-stream'),
      });
    }
  }
  return [...groups.values()].filter((g) => g.ops.length > 0);
}

/**
 * The URL to try an operation with: path parameters filled in (encoded),
 * filled query parameters appended. Missing required ones are reported instead.
 */
export function tryUrl(
  path: string,
  params: Pick<Param, 'name' | 'in' | 'required'>[],
  values: Record<string, string>,
): { url: string } | { missing: string[] } {
  const val = (n: string) => (values[n] ?? '').trim();
  const missing = params.filter((p) => p.required && !val(p.name)).map((p) => p.name);
  if (missing.length) return { missing };
  let url = path;
  for (const p of params.filter((p) => p.in === 'path')) url = url.replace(`{${p.name}}`, encodeURIComponent(val(p.name)));
  const q = new URLSearchParams();
  for (const p of params.filter((p) => p.in === 'query' && val(p.name))) q.set(p.name, val(p.name));
  const qs = q.toString();
  return { url: qs ? `${url}?${qs}` : url };
}

export interface SseEvent {
  event: string;
  data: string;
}

/**
 * Splits server-sent event text into whole events; `rest` is an unfinished
 * event to prepend to the next chunk. Comment lines (`: ping`) are dropped.
 */
export function parseSse(text: string): { events: SseEvent[]; rest: string } {
  const norm = text.replace(/\r\n?/g, '\n');
  const blocks = norm.split('\n\n');
  const rest = blocks.pop() ?? '';
  const events: SseEvent[] = [];
  for (const b of blocks) {
    let event = 'message';
    const data: string[] = [];
    for (const line of b.split('\n')) {
      if (!line || line.startsWith(':')) continue;
      const i = line.indexOf(':');
      const field = i < 0 ? line : line.slice(0, i);
      const value = i < 0 ? '' : line.slice(i + 1).replace(/^ /, '');
      if (field === 'event') event = value;
      else if (field === 'data') data.push(value);
    }
    if (data.length) events.push({ event, data: data.join('\n') });
  }
  return { events, rest };
}

/** JSON indented by two spaces; anything else (or JSON that does not parse) as it came. */
export function prettyBody(contentType: string, text: string): string {
  if (!/json/i.test(contentType)) return text;
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/** Text split on backtick pairs, for descriptions that mark code with them. */
export function inlineCode(text: string): { code: boolean; text: string }[] {
  const bits = text.split('`');
  if (bits.length % 2 === 0) return [{ code: false, text }];
  return bits.map((t, i) => ({ code: i % 2 === 1, text: t })).filter((b) => b.text);
}

/** The first sentence of a description (ends at '. ' outside backticks). */
export function firstSentence(text: string): string {
  let inCode = false;
  for (let i = 0; i < text.length; i++) {
    if (text[i] === '`') inCode = !inCode;
    else if (!inCode && text[i] === '.' && (i === text.length - 1 || text[i + 1] === ' ')) return text.slice(0, i + 1);
  }
  return text;
}

const STATUS: Record<number, string> = {
  200: 'OK',
  201: 'Created',
  204: 'No Content',
  400: 'Bad Request',
  401: 'Unauthorized',
  403: 'Forbidden',
  404: 'Not Found',
  429: 'Too Many Requests',
  500: 'Internal Server Error',
  503: 'Service Unavailable',
};
/** The reason phrase (HTTP/2 responses carry none of their own). */
export const statusText = (code: number): string => STATUS[code] ?? '';

/**
 * An operation's card text: a title (the summary, else the description's
 * first sentence) and the rest of the description. utoipa takes the summary
 * from the doc comment's first line, which need not be a prefix of the
 * description; then the whole description is the rest.
 */
export function opText(summary: string, description: string): { title: string; rest: string } {
  const title = summary || firstSentence(description);
  if (!description || description === title) return { title, rest: '' };
  return { title, rest: description.startsWith(title) ? description.slice(title.length).trim() : description };
}
