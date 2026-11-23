import { describe, expect, it } from 'vitest';
import {
  firstSentence,
  opText,
  groupOperations,
  inlineCode,
  parseSse,
  prettyBody,
  schemaLabel,
  schemaRows,
  statusText,
  tryUrl,
  type OpenApiDoc,
} from './apiDocs';

const err = { $ref: '#/components/schemas/ErrorBody' };
const doc: OpenApiDoc = {
  openapi: '3.1.0',
  info: { title: 'Loghub API', version: '0.1.0' },
  tags: [
    { name: 'summary', description: 'Hub-wide counts and peaks.' },
    { name: 'guests', description: 'Guests.' },
    { name: 'tokens', description: 'Tokens.' },
  ],
  paths: {
    '/api/v1/tokens/{id}': {
      delete: {
        tags: ['tokens'],
        operationId: 'revoke',
        description: 'Revoke one token. Required scope: admin.',
        parameters: [{ name: 'id', in: 'path', required: true, schema: { type: 'integer' } }],
        responses: { '204': { description: 'Revoked.' } },
        'x-scope': 'admin',
      },
    },
    '/api/v1/tokens': {
      post: {
        tags: ['tokens'],
        operationId: 'create',
        requestBody: { content: { 'application/json': { schema: { $ref: '#/components/schemas/CreateBody' } } }, required: true },
        responses: { '201': { description: 'Made.' } },
        'x-scope': 'admin',
      },
      get: { tags: ['tokens'], operationId: 'list', responses: { '200': { description: 'OK.' } }, 'x-scope': 'admin' },
    },
    '/api/v1/summary': {
      get: {
        tags: ['summary'],
        operationId: 'summary_handler',
        description: 'Counts and peaks. Required scope: read:metrics.',
        responses: {
          '200': { description: 'OK.', content: { 'application/json': { schema: { $ref: '#/components/schemas/SummaryView' } } } },
          '401': { description: 'No credential.', content: { 'application/json': { schema: err } } },
        },
        'x-scope': 'read:metrics',
      },
    },
    '/api/v1/odd': { get: { tags: ['extra'], responses: {} } },
  },
  components: {
    schemas: {
      Peak: {
        type: 'object',
        required: ['pct', 'name'],
        properties: { name: { type: 'string' }, pct: { type: 'number', description: 'Percent, `one` decimal.' } },
      },
      ErrorBody: { type: 'object', required: ['error'], properties: { error: { type: 'string' } } },
    },
  },
};

describe('groupOperations', () => {
  const groups = groupOperations(doc);

  it('groups by tag in the document order, unknown tags last', () => {
    expect(groups.map((g) => g.tag)).toEqual(['summary', 'tokens', 'extra']);
    expect(groups[0].description).toBe('Hub-wide counts and peaks.');
  });

  it('sorts by path, then GET, POST, PUT, DELETE', () => {
    expect(groups[1].ops.map((o) => `${o.method} ${o.path}`)).toEqual([
      'GET /api/v1/tokens',
      'POST /api/v1/tokens',
      'DELETE /api/v1/tokens/{id}',
    ]);
  });

  it('reads scope, responses, schema names and the request body', () => {
    const s = groups[0].ops[0];
    expect(s).toMatchObject({ id: 'summary_handler', method: 'GET', scope: 'read:metrics', stream: false });
    expect(s.responses).toEqual([
      { status: '200', description: 'OK.', schema: 'SummaryView', type: 'application/json' },
      { status: '401', description: 'No credential.', schema: 'ErrorBody', type: 'application/json' },
    ]);
    expect(groups[1].ops[1].body).toBe('CreateBody');
    expect(groups[2].ops[0].scope).toBeNull();
  });

  it('marks event streams', () => {
    const d: OpenApiDoc = {
      ...doc,
      paths: { '/s': { get: { tags: ['summary'], responses: { '200': { description: 'Events.', content: { 'text/event-stream': { schema: { type: 'string' } } } } } } } },
    };
    expect(groupOperations(d)[0].ops[0].stream).toBe(true);
  });
});

describe('schemaLabel', () => {
  it('names refs, nullable unions, arrays and type lists', () => {
    expect(schemaLabel({ $ref: '#/components/schemas/Peak' })).toBe('Peak');
    expect(schemaLabel({ oneOf: [{ $ref: '#/components/schemas/Peak' }, { type: 'null' }] })).toBe('Peak | null');
    expect(schemaLabel({ type: 'array', items: { type: 'string' } })).toBe('string[]');
    expect(schemaLabel({ type: ['integer', 'null'], format: 'int64' })).toBe('integer | null');
    expect(schemaLabel({ type: 'integer', minimum: 1, maximum: 60 })).toBe('integer 1..60');
    expect(schemaLabel(undefined)).toBe('');
  });
});

describe('schemaRows', () => {
  it('lists properties, required first as declared', () => {
    expect(schemaRows(doc.components!.schemas!.Peak)).toEqual([
      { name: 'name', type: 'string', required: true, description: '' },
      { name: 'pct', type: 'number', required: true, description: 'Percent, `one` decimal.' },
    ]);
  });
});

describe('tryUrl', () => {
  const params = [
    { name: 'id', in: 'path' as const, required: true },
    { name: 'minutes', in: 'query' as const, required: false },
    { name: 'guest', in: 'query' as const, required: false },
  ];

  it('fills path params and appends the filled query params', () => {
    expect(tryUrl('/api/v1/x/{id}', params, { id: 'pve1/qemu 100', minutes: ' 30 ', guest: '' })).toEqual({
      url: '/api/v1/x/pve1%2Fqemu%20100?minutes=30',
    });
  });

  it('reports missing required params', () => {
    expect(tryUrl('/api/v1/x/{id}', params, {})).toEqual({ missing: ['id'] });
  });
});

describe('parseSse', () => {
  it('splits events, joins data lines and keeps the unfinished rest', () => {
    const r = parseSse(': ping\n\nevent: summary\ndata: {"a":1}\n\nevent: metrics\r\ndata: x\r\ndata: y\r\n\r\nevent: inv');
    expect(r.events).toEqual([
      { event: 'summary', data: '{"a":1}' },
      { event: 'metrics', data: 'x\ny' },
    ]);
    expect(r.rest).toBe('event: inv');
  });

  it('names an unnamed event "message"', () => {
    expect(parseSse('data: hi\n\n').events).toEqual([{ event: 'message', data: 'hi' }]);
  });
});

describe('prettyBody', () => {
  it('indents JSON and leaves other text alone', () => {
    expect(prettyBody('application/json', '{"a":[1]}')).toBe('{\n  "a": [\n    1\n  ]\n}');
    expect(prettyBody('application/json', 'not json')).toBe('not json');
    expect(prettyBody('text/plain; version=0.0.4', '# HELP x\nx 1\n')).toBe('# HELP x\nx 1\n');
  });
});

describe('inlineCode', () => {
  it('splits text on backticks', () => {
    expect(inlineCode('Use `guest` or `source`.')).toEqual([
      { code: false, text: 'Use ' },
      { code: true, text: 'guest' },
      { code: false, text: ' or ' },
      { code: true, text: 'source' },
      { code: false, text: '.' },
    ]);
    expect(inlineCode('odd ` tick')).toEqual([{ code: false, text: 'odd ` tick' }]);
  });
});

describe('firstSentence', () => {
  it('takes the first sentence', () => {
    expect(firstSentence('Counts and peaks. Required scope: read:metrics.')).toBe('Counts and peaks.');
    expect(firstSentence('One `a.b` field. More.')).toBe('One `a.b` field.');
    expect(firstSentence('')).toBe('');
  });
});

describe('statusText', () => {
  it('names the statuses the API sends', () => {
    expect(statusText(200)).toBe('OK');
    expect(statusText(400)).toBe('Bad Request');
    expect(statusText(403)).toBe('Forbidden');
    expect(statusText(599)).toBe('');
  });
});

describe('opText', () => {
  it('splits a description into its title and the rest', () => {
    expect(opText('', 'Counts and peaks. Required scope: read:metrics.')).toEqual({
      title: 'Counts and peaks.',
      rest: 'Required scope: read:metrics.',
    });
  });

  it('keeps the whole description when the summary is not its start', () => {
    // utoipa takes the summary from the doc comment's first line, which can
    // stop part way through the description's first sentence.
    const summary = 'Up to one hour of CPU/RAM points for one guest or one source.';
    const description = 'Up to one hour of CPU/RAM points for one guest or one source, oldest first. Required scope: read:metrics.';
    expect(opText(summary, description)).toEqual({ title: summary, rest: description });
  });

  it('drops a description that only repeats the summary', () => {
    expect(opText('Summary.', 'Summary.')).toEqual({ title: 'Summary.', rest: '' });
    expect(opText('Summary.', 'Summary. More.')).toEqual({ title: 'Summary.', rest: 'More.' });
    expect(opText('Summary.', '')).toEqual({ title: 'Summary.', rest: '' });
  });
});
