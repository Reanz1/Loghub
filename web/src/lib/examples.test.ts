import { describe, expect, it } from 'vitest';
import {
  SUMMARY_FIELDS,
  TOKEN_PLACEHOLDER,
  browserFetchJs,
  buildExamples,
  exampleToken,
  dashyYaml,
  glanceYaml,
  homeAssistantSecrets,
  homeAssistantYaml,
  homepageYaml,
  prometheusYaml,
  scriptsShell,
} from './examples';

const hubUrl = 'https://192.0.2.10:8443';
const input = { hubUrl };
const TOKEN = 'lht_' + 'A'.repeat(43);

/**
 * A tiny YAML shape check, enough for the examples (no new dependency):
 * spaces only, indents in steps of two, no line indented more than one step
 * past its parent, block scalars (`|`) skipped. Returns the problems found
 * and the key paths seen, list items written as `-`, e.g. `rest.-.sensor.-.name`.
 */
function yamlShape(text: string): { problems: string[]; paths: Set<string> } {
  const problems: string[] = [];
  const paths = new Set<string>();
  /** Open parents: indent of the key (or list dash) and its path segment. */
  const stack: { indent: number; seg: string }[] = [];
  let blockIndent: number | null = null;
  text.split('\n').forEach((raw, n) => {
    const where = `line ${n + 1}`;
    if (/\t/.test(raw)) problems.push(`${where}: tab`);
    if (/\s+$/.test(raw)) problems.push(`${where}: trailing space`);
    const line = raw.replace(/\s+$/, '');
    if (!line.trim() || line.trim().startsWith('#')) return;
    let indent = line.length - line.trimStart().length;
    if (blockIndent !== null) {
      if (indent > blockIndent) return;
      blockIndent = null;
    }
    if (indent % 2) problems.push(`${where}: odd indent ${indent}`);
    while (stack.length && stack[stack.length - 1].indent >= indent) stack.pop();
    const parent = stack[stack.length - 1];
    if (parent && indent > parent.indent + 4) problems.push(`${where}: indent jumps from ${parent.indent} to ${indent}`);
    let rest = line.trimStart();
    // `- key: value` opens a list item, then a key inside it.
    while (rest.startsWith('- ') || rest === '-') {
      stack.push({ indent, seg: '-' });
      indent += 2;
      rest = rest.slice(2);
    }
    const m = rest.match(/^("[^"]*"|[A-Za-z0-9_.\- ]+?):(?:\s+(.*))?$/);
    if (!m) {
      // A bare scalar list item (`- item`) or a flow value; nothing to track.
      if (!stack.length || stack[stack.length - 1].seg !== '-') problems.push(`${where}: not a key: ${rest}`);
      return;
    }
    const key = m[1].replace(/^"|"$/g, '');
    const value = m[2] ?? '';
    if (/^"/.test(value) && !/"$/.test(value)) problems.push(`${where}: unclosed quote`);
    paths.add([...stack.map((s) => s.seg), key].join('.'));
    if (value === '|' || value === '>') blockIndent = indent;
    if (!value || value === '|' || value === '>') stack.push({ indent, seg: key });
  });
  return { problems, paths };
}

describe('yamlShape (the test helper)', () => {
  it('reads key paths and catches bad indents', () => {
    const ok = yamlShape('a:\n  - b: 1\n    c:\n      d: "x"\n  - e: |\n      raw: { not: yaml\n');
    expect(ok.problems).toEqual([]);
    expect([...ok.paths]).toEqual(['a', 'a.-.b', 'a.-.c', 'a.-.c.d', 'a.-.e']);
    expect(yamlShape('a:\n   b: 1\n').problems).toEqual(['line 2: odd indent 3']);
    expect(yamlShape('a:\n\tb: 1\n').problems[0]).toMatch(/tab/);
    expect(yamlShape('a:\n        b: 1\n').problems[0]).toMatch(/jumps/);
  });
});

const yamlExamples = {
  homeAssistant: homeAssistantYaml,
  homeAssistantSecrets,
  homepage: homepageYaml,
  glance: glanceYaml,
  dashy: dashyYaml,
  prometheus: prometheusYaml,
};

describe('examples: YAML shape', () => {
  for (const [name, fn] of Object.entries(yamlExamples)) {
    it(`${name} is well-formed YAML`, () => {
      expect(yamlShape(fn(input)).problems).toEqual([]);
    });
  }

  it('Home Assistant: a rest block with headers, verify_ssl and five sensors', () => {
    const y = homeAssistantYaml(input);
    const { paths } = yamlShape(y);
    for (const p of [
      'rest',
      'rest.-.resource',
      'rest.-.headers.Authorization',
      'rest.-.verify_ssl',
      'rest.-.scan_interval',
      'rest.-.sensor',
      'rest.-.sensor.-.name',
      'rest.-.sensor.-.unique_id',
      'rest.-.sensor.-.value_template',
      'rest.-.sensor.-.unit_of_measurement',
    ]) {
      expect(paths, p).toContain(p);
    }
    expect(y).toContain('resource: "https://192.0.2.10:8443/api/v1/summary"');
    expect(y).toContain('verify_ssl: false');
    expect(y).toContain('Authorization: !secret loghub_auth');
    expect(y.match(/^ {6}- name: /gm)).toHaveLength(5);
    expect(y.match(/unit_of_measurement: "%"/g)).toHaveLength(2);
    for (const f of SUMMARY_FIELDS) expect(y).toContain(`value_json.${f}`);
  });

  it('Home Assistant: the token sits in secrets.yaml with Bearer', () => {
    expect(homeAssistantSecrets(input)).toContain(`loghub_auth: "Bearer ${TOKEN_PLACEHOLDER}"`);
    expect(homeAssistantSecrets({ hubUrl, token: TOKEN })).toContain(`loghub_auth: "Bearer ${TOKEN}"`);
  });

  it('Home Assistant: the peaks are unavailable, not 0, when no host reports', () => {
    const y = homeAssistantYaml(input);
    expect(yamlShape(y).paths).toContain('rest.-.sensor.-.availability');
    expect(y).toContain('availability: "{{ value_json.cpu_max is not none }}"');
    expect(y).toContain('availability: "{{ value_json.mem_max is not none }}"');
    expect(y).toContain('value_template: "{{ value_json.cpu_max.pct }}"');
  });

  it('Homepage and Dashy: a missing peak shows a dash, not NaN%', () => {
    // Homepage's getValue gives null for cpu_max.pct when cpu_max is null, and
    // its percent format turns null into "NaN%"; text + remap + suffix does not.
    for (const y of [homepageYaml(input), dashyYaml(input)]) {
      expect(y).not.toContain('format: percent');
      for (const f of ['cpu_max.pct', 'mem_max.pct']) {
        const at = y.indexOf(`- field: ${f}\n`);
        const item = y.slice(at, y.indexOf('- field:', at + 1));
        expect(item).toContain('format: text');
        expect(item).toContain('suffix: "%"');
        expect(item).toMatch(/remap:\n\s+- value: null\n\s+to: "-"/);
      }
    }
  });

  it('Homepage: a customapi widget with the five mappings, all shown', () => {
    const y = homepageYaml(input);
    const { paths } = yamlShape(y);
    const w = '-.Monitoring.-.Loghub.widget';
    for (const p of ['type', 'url', 'headers.Authorization', 'display', 'mappings', 'mappings.-.field', 'mappings.-.label', 'mappings.-.format']) {
      expect(paths, p).toContain(`${w}.${p}`);
    }
    expect(y).toContain('type: customapi');
    expect(y).toContain('display: list');
    for (const f of SUMMARY_FIELDS) expect(y).toContain(`- field: ${f}\n`);
  });

  it('Glance: a custom-api widget with allow-insecure and a template', () => {
    const y = glanceYaml(input);
    const { paths } = yamlShape(y);
    for (const p of ['-.type', '-.url', '-.allow-insecure', '-.headers.Authorization', '-.template']) {
      expect(paths, p).toContain(p);
    }
    expect(y).toContain('type: custom-api');
    expect(y).toContain('allow-insecure: true');
    for (const f of SUMMARY_FIELDS) expect(y).toContain(`"${f}"`);
    // Glance expands ${NAME} anywhere in the file, comments included: an
    // unset name would stop it loading the config.
    expect(y).not.toMatch(/(^|[^\\])\$\{/m);
  });

  it('Dashy: a proxied customapi widget that accepts the self-signed certificate', () => {
    const y = dashyYaml(input);
    const { paths } = yamlShape(y);
    const w = 'sections.-.widgets.-';
    for (const p of ['type', 'useProxy', 'allowInsecure', 'options.url', 'options.headers.Authorization', 'options.mappings.-.field']) {
      expect(paths, p).toContain(`${w}.${p}`);
    }
    for (const f of SUMMARY_FIELDS) expect(y).toContain(`- field: ${f}\n`);
  });

  it('Prometheus: an https scrape job with bearer credentials', () => {
    const y = prometheusYaml(input);
    const { paths } = yamlShape(y);
    const j = 'scrape_configs.-';
    for (const p of ['job_name', 'scheme', 'metrics_path', 'authorization.type', 'authorization.credentials', 'tls_config.insecure_skip_verify', 'static_configs.-.targets']) {
      expect(paths, p).toContain(`${j}.${p}`);
    }
    expect(y).toContain('scheme: https');
    expect(y).toContain('metrics_path: /api/v1/metrics');
    expect(y).toContain('targets: ["192.0.2.10:8443"]');
    expect(y).toContain(`credentials: "${TOKEN_PLACEHOLDER}"`);
  });
});

describe('examples: scripts', () => {
  it('curl for summary, history and the stream, certificate handled', () => {
    const s = scriptsShell(input);
    expect(s).toContain("HUB='https://192.0.2.10:8443'");
    expect(s).toContain(`TOKEN='${TOKEN_PLACEHOLDER}'`);
    expect(s).toContain('"$HUB/api/v1/summary"');
    expect(s).toMatch(/"\$HUB\/api\/v1\/metrics\/history\?guest=GUEST_ID&minutes=\d+"/);
    expect(s).toMatch(/curl -N [^\n]*"\$HUB\/api\/v1\/stream/);
    for (const line of s.split('\n').filter((l) => l.startsWith('curl'))) {
      expect(line).toContain(' -k ');
      expect(line).toContain('-H "Authorization: Bearer $TOKEN"');
    }
    expect(s).toContain('--pinnedpubkey');
  });

  it('browser fetch sends the bearer header', () => {
    const js = browserFetchJs(input);
    expect(js).toContain("fetch('https://192.0.2.10:8443/api/v1/summary'");
    expect(js).toContain(`Authorization: 'Bearer ${TOKEN_PLACEHOLDER}'`);
  });
});

describe('exampleToken', () => {
  it('fills in only a token that can read metrics and nothing else', () => {
    expect(exampleToken(null)).toBeNull();
    expect(exampleToken({ scopes: ['read:metrics'], secret: TOKEN })).toBe(TOKEN);
    expect(exampleToken({ scopes: ['admin'], secret: TOKEN })).toBeNull();
    expect(exampleToken({ scopes: ['read:metrics', 'read:logs'], secret: TOKEN })).toBeNull();
    expect(exampleToken({ scopes: ['read:logs'], secret: TOKEN })).toBeNull();
    expect(exampleToken({ scopes: [], secret: TOKEN })).toBeNull();
  });
});

describe('buildExamples', () => {
  const tabs = buildExamples(input);

  it('has the six tabs in order, each needing read:metrics', () => {
    expect(tabs.map((t) => t.label)).toEqual([
      'Home Assistant',
      'Homepage',
      'Glance',
      'Homarr / Dashy',
      'Prometheus / Grafana',
      'KDE Plasma / scripts',
    ]);
    expect(new Set(tabs.map((t) => t.id)).size).toBe(tabs.length);
    for (const t of tabs) {
      expect(t.scope).toBe('read:metrics');
      expect(t.blocks.length).toBeGreaterThan(0);
      expect(t.tls.length).toBeGreaterThan(20);
    }
  });

  it('every tab says how to handle the self-signed certificate', () => {
    const tls: Record<string, RegExp> = {
      'home-assistant': /verify_ssl: false/,
      homepage: /certificate/i,
      glance: /allow-insecure: true/,
      'homarr-dashy': /allowInsecure: true/,
      prometheus: /insecure_skip_verify: true/,
      scripts: / -k /,
    };
    for (const t of tabs) {
      expect(t.blocks.map((b) => b.code).join('\n'), t.id).toMatch(tls[t.id]);
      expect(t.tls, t.id).toMatch(/certificate/i);
    }
  });

  it('every block names the scope its token needs', () => {
    for (const t of tabs) {
      for (const b of t.blocks.filter((b) => b.code.includes('Bearer') || b.code.includes('credentials'))) {
        expect(b.code, `${t.id}: ${b.title}`).toContain('read:metrics');
      }
    }
  });

  it('uses the placeholder without a token and the token when given', () => {
    const all = (i: { hubUrl: string; token?: string | null }) =>
      buildExamples(i)
        .flatMap((t) => t.blocks.map((b) => b.code))
        .join('\n');
    expect(all(input)).toContain(TOKEN_PLACEHOLDER);
    expect(all({ hubUrl, token: null })).toContain(TOKEN_PLACEHOLDER);
    const withToken = all({ hubUrl, token: TOKEN });
    expect(withToken).toContain(TOKEN);
    expect(withToken).not.toContain(TOKEN_PLACEHOLDER);
  });

  it('drops a trailing slash from the hub URL', () => {
    const t = buildExamples({ hubUrl: hubUrl + '/' });
    expect(t.flatMap((x) => x.blocks.map((b) => b.code)).join('\n')).not.toContain('8443//');
  });

  it('matches the snapshots', () => {
    for (const t of tabs) {
      for (const b of t.blocks) expect(b.code).toMatchSnapshot(`${t.id} · ${b.title}`);
    }
  });
});
