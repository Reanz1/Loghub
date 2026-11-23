/**
 * Ready-made configs for the API page: Home Assistant, Homepage, Glance,
 * Dashy and browser widgets (Homarr), Prometheus and shell scripts. Pure
 * functions of the hub URL and, when the user has just made one on this page
 * visit, the token; otherwise the placeholder `YOUR_TOKEN`.
 *
 * The syntax follows each tool's own documentation (checked 2026-11-22):
 * Home Assistant RESTful integration (`rest:`), Homepage `customapi`, Glance
 * `custom-api`, Dashy `customapi`, Prometheus `scrape_configs`. The hub's
 * certificate is self-signed, so every example says how to accept it and how
 * to trust it properly instead.
 *
 * Nothing here stores or logs the token.
 */

import { GLANCE_TEMPLATE_ALL, GLANCE_TEMPLATE_COMPACT, GLANCE_TEMPLATE_GUEST } from './glanceTemplates';

export const TOKEN_PLACEHOLDER = 'YOUR_TOKEN';

export interface ExampleInput {
  hubUrl: string;
  token?: string | null;
  /** Glance, one widget per guest: the guests to make widgets for, in order. */
  guests?: readonly GlanceGuest[];
}

/**
 * The secret to put in the examples: only a token whose scopes are exactly
 * `read:metrics`. A broader one (admin, read:logs) must not end up pasted
 * into a dashboard's config; the examples keep the placeholder instead.
 */
export function exampleToken(made: { scopes: readonly string[]; secret: string } | null): string | null {
  return made && made.scopes.length === 1 && made.scopes[0] === 'read:metrics' ? made.secret : null;
}

export interface ExampleBlock {
  /** File name or what the block is, e.g. `configuration.yaml`. */
  title: string;
  code: string;
}

export interface Example {
  id: string;
  label: string;
  /** The scope the token needs. */
  scope: 'read:metrics';
  /** One or two plain sentences: what this gives you and where it goes. */
  lede: string;
  /** The self-signed certificate: what the example does and what is better. */
  tls: string;
  /** The default layout's blocks (the first of `layouts` when there are some). */
  blocks: ExampleBlock[];
  /** Ways to lay the same thing out, for the page to choose between (Glance). */
  layouts?: ExampleLayout[];
}

const SCOPE_LINE = 'Token scope: read:metrics.';

function parts(i: ExampleInput) {
  const hub = i.hubUrl.replace(/\/+$/, '');
  return { hub, host: new URL(hub).host, token: i.token || TOKEN_PLACEHOLDER };
}

/** The command that saves the hub's certificate, for clients that can trust a file. */
const saveCert = (host: string) => `openssl s_client -connect ${host} </dev/null 2>/dev/null | openssl x509 > loghub.crt`;

const lines = (...l: string[]) => l.join('\n') + '\n';

export function homeAssistantYaml(i: ExampleInput): string {
  const { hub } = parts(i);
  const sensor = (name: string, id: string, template: string, peak?: string) => [
    `      - name: "${name}"`,
    `        unique_id: ${id}`,
    // A peak is null while no host reports fresh figures: unavailable, not 0.
    ...(peak ? [`        availability: "{{ value_json.${peak} is not none }}"`] : []),
    `        value_template: "${template}"`,
    ...(peak ? ['        unit_of_measurement: "%"'] : []),
    '        state_class: measurement',
  ];
  return lines(
    '# configuration.yaml: Loghub sensors (RESTful integration).',
    `# ${SCOPE_LINE} The Authorization value comes from secrets.yaml.`,
    "# verify_ssl: false accepts the hub's self-signed certificate. Better: reach",
    '# the hub through a reverse proxy with a trusted certificate and drop it.',
    'rest:',
    `  - resource: "${hub}/api/v1/summary"`,
    '    headers:',
    '      Authorization: !secret loghub_auth',
    '    verify_ssl: false',
    '    scan_interval: 30',
    '    timeout: 10',
    '    sensor:',
    ...sensor('Loghub running guests', 'loghub_guests_running', '{{ value_json.guests.running }}'),
    ...sensor('Loghub containers down', 'loghub_containers_down', '{{ value_json.containers.down }}'),
    ...sensor('Loghub highest CPU', 'loghub_cpu_max', '{{ value_json.cpu_max.pct }}', 'cpu_max'),
    ...sensor('Loghub highest RAM', 'loghub_mem_max', '{{ value_json.mem_max.pct }}', 'mem_max'),
    ...sensor('Loghub errors last hour', 'loghub_errors_1h', '{{ value_json.errors_1h }}'),
  );
}

export function homeAssistantSecrets(i: ExampleInput): string {
  const { token } = parts(i);
  return lines(`# secrets.yaml, next to configuration.yaml. ${SCOPE_LINE}`, `loghub_auth: "Bearer ${token}"`);
}

/** The `/api/v1/summary` fields every dashboard example shows: field, label, is a peak. */
const MAPPINGS: [field: string, label: string, peak: boolean][] = [
  ['guests.running', 'Running guests', false],
  ['containers.down', 'Containers down', false],
  ['cpu_max.pct', 'Highest CPU', true],
  ['mem_max.pct', 'Highest RAM', true],
  ['errors_1h', 'Errors last hour', false],
];
export const SUMMARY_FIELDS: readonly string[] = MAPPINGS.map(([f]) => f);
/**
 * customapi mappings (Homepage; Dashy's widget takes the same). A peak is
 * null while no host reports fresh figures, and `format: percent` would show
 * that as "NaN%", so peaks are text with a "%" suffix and null remapped to "-".
 */
const mappings = (pad: string) =>
  MAPPINGS.flatMap(([f, l, peak]) =>
    peak
      ? [
          `${pad}- field: ${f}`,
          `${pad}  label: ${l}`,
          `${pad}  format: text`,
          `${pad}  suffix: "%"`,
          `${pad}  remap:`,
          `${pad}    - value: null`,
          `${pad}      to: "-"`,
        ]
      : [`${pad}- field: ${f}`, `${pad}  label: ${l}`, `${pad}  format: number`],
  );

export function homepageYaml(i: ExampleInput): string {
  const { hub, token } = parts(i);
  return lines(
    '# services.yaml: a Loghub tile with five figures (customapi widget).',
    `# ${SCOPE_LINE} To keep it out of this file, set HOMEPAGE_VAR_LOGHUB_TOKEN`,
    '# and write the header as: Bearer {{HOMEPAGE_VAR_LOGHUB_TOKEN}}',
    "# Homepage calls the hub from its server and does not check certificates, so",
    "# the hub's self-signed one works as is: keep both on a network you trust.",
    '# display: list shows all five; the default block view shows only four.',
    '- Monitoring:',
    '    - Loghub:',
    `        href: ${hub}`,
    '        description: Logs, guests and containers',
    '        widget:',
    '          type: customapi',
    `          url: ${hub}/api/v1/summary`,
    '          refreshInterval: 30000',
    '          headers:',
    `            Authorization: Bearer ${token}`,
    '          display: list',
    '          mappings:',
    ...mappings('            '),
  );
}

/** The three Glance widgets the API page offers; see GLANCE_LAYOUTS. */
export type GlanceLayout = 'all' | 'per-guest' | 'compact';

/** A guest for the one-widget-per-guest layout: its id and the widget title. */
export interface GlanceGuest {
  id: string;
  name: string;
}

/** What a guest is, as the guest list shows it: `VM 101`, `LXC 105` or `host`. */
export function guestKindLabel(g: { kind: string; vmid: number | null }): string {
  if (g.kind === 'qemu') return `VM ${g.vmid ?? '?'}`;
  if (g.kind === 'lxc') return `LXC ${g.vmid ?? '?'}`;
  return 'host';
}

/** A guest name as a YAML value: bare when that is safe, else double-quoted. */
function yamlTitle(name: string): string {
  // Glance expands a dollar sign followed by a brace anywhere in the file.
  const s = name.replace(/\$\{/g, '$ {');
  return /^[A-Za-z0-9][A-Za-z0-9 ._()/-]*$/.test(s) && !/ $/.test(s) ? s : JSON.stringify(s);
}

const indent = (text: string, pad: string) =>
  text
    .replace(/\n$/, '')
    .split('\n')
    .map((l) => (l ? pad + l : l));

/** The comment lines on the token: where it comes from and how to keep it out of the file. */
function glanceTokenNote(hasToken: boolean): string[] {
  return [
    ...(hasToken
      ? ['# Token scope: read:metrics. The header carries the token made on the API page.']
      : [
          `# Token scope: read:metrics. Replace ${TOKEN_PLACEHOLDER} with a Loghub API token that`,
          '# has only that scope (API page, New token).',
        ]),
    '# Better: keep the token out of glance.yml with an environment variable or a',
    '# Docker secret (Glance docs, "Environment variables"). Do not write that',
    '# syntax inside a comment here: Glance expands it in comments too.',
  ];
}

/** The widget's connection settings, up to and including allow-insecure. */
function glanceRequest(hub: string, token: string): string[] {
  return [
    '  cache: 15s',
    `  url: ${hub}`,
    '  headers:',
    `    Authorization: Bearer ${token}`,
    '    Accept: application/json',
    "  # Loghub ships a self-signed certificate. This skips verification for this",
    '  # widget only. Better: give the hub a certificate Glance trusts (your own CA',
    '  # mounted into the Glance container, or a reverse proxy with a real one),',
    '  # then delete this line.',
    '  allow-insecure: true',
  ];
}

/** Layout A: one widget, every guest with its containers. */
export function glanceAllYaml(i: ExampleInput): string {
  const { hub, token } = parts(i);
  return lines(
    '# Loghub for Glance, variant A: one widget, all guests.',
    "# Every guest with CPU and RAM bars (the look of Glance's server-stats widget)",
    '# and its Docker containers listed beneath it with CPU % and RAM %.',
    '# Works in a small or a full column. Tested on Glance v0.8.8.',
    '#',
    "# Paste this item under a column's `widgets:` list.",
    ...glanceTokenNote(!!i.token),
    '#',
    '# Order: running guests first, then stopped ones, each group by name.',
    '# Containers under a guest: the ones that are down first (so they are never',
    '# hidden behind SHOW MORE), then running ones by RAM, highest first.',
    '# Guests removed from Proxmox are not shown.',
    '- type: custom-api',
    '  title: Loghub',
    `  title-url: ${hub}/`,
    ...glanceRequest(`${hub}/api/v1/guests`, token),
    '  options:',
    '    high-pct: 85          # CPU or RAM at or above this turns red',
    '    collapse-after: 6     # containers shown per guest before "SHOW MORE"',
    '  template: |',
    ...indent(GLANCE_TEMPLATE_ALL, '    '),
  );
}

/**
 * Layout B: one widget per guest. The first carries every setting under the
 * `&loghub-guest` anchor; each further guest merges it (`<<:`) and sets its
 * own title and URL. Without guests, two placeholder items show the pattern.
 */
export function glanceGuestsYaml(i: ExampleInput): string {
  const { hub, token } = parts(i);
  const picked = i.guests ?? [];
  const items = picked.length
    ? picked.map((g) => ({ title: yamlTitle(g.name), id: encodeURIComponent(g.id) }))
    : [
        { title: 'First guest', id: 'YOUR-GUEST-ID' },
        { title: 'Second guest', id: 'YOUR-GUEST-ID' },
      ];
  const [first, ...rest] = items;
  return lines(
    '# Loghub for Glance, variant B: one widget per guest.',
    "# Each widget shows one guest's CPU and RAM bars and its Docker containers in",
    "# the row style of Glance's own docker-containers widget. Place each guest in",
    '# whichever column you like. Works in a small or a full column (containers',
    '# spread into 2-3 columns when the widget is wide). Tested on Glance v0.8.8.',
    '#',
    `# Paste ${items.length === 1 ? 'this item' : 'these items'} under a column's \`widgets:\` list. The first item carries the`,
    '# shared settings under the `&loghub-guest` anchor; every further guest is a',
    '# short `<<: *loghub-guest` item with its own title and URL. YAML anchors only',
    '# work inside one file: if you split glance.yml with $include, keep the anchor',
    '# item and its copies in the same file, or repeat the full item.',
    '#',
    ...glanceTokenNote(!!i.token),
    '#',
    picked.length
      ? "# For another guest, add a short item with that guest's id. List the ids with:"
      : "# Replace YOUR-GUEST-ID with each guest's id. List the ids with:",
    `#   curl -sk -H "Authorization: Bearer $TOKEN" ${hub}/api/v1/guests | jq -r '.guests[] | "\\(.id)  \\(.name)"'`,
    '#',
    '# Order of containers: the ones that are down first, then running ones by RAM,',
    '# highest first.',
    '- &loghub-guest',
    '  type: custom-api',
    `  title: ${first.title}`,
    ...glanceRequest(`${hub}/api/v1/guests/${first.id}`, token),
    '  options:',
    '    high-pct: 85          # CPU or RAM at or above this turns red',
    '  template: |',
    ...indent(GLANCE_TEMPLATE_GUEST, '    '),
    ...rest.flatMap((g) => ['', '- <<: *loghub-guest', `  title: ${g.title}`, `  url: ${hub}/api/v1/guests/${g.id}`]),
  );
}

/** Layout C: compact, one line per guest and its notable containers. */
export function glanceCompactYaml(i: ExampleInput): string {
  const { hub, token } = parts(i);
  return lines(
    '# Loghub for Glance, variant C: compact.',
    '# One line per guest with CPU % and RAM %, then, indented beneath it, every',
    '# container that is down and the top containers by RAM in the same two',
    '# columns, with "+N more" for the rest. Built for a small (300 px) column; also reads in',
    '# a full one. Tested on Glance v0.8.8.',
    '#',
    "# Paste this item under a column's `widgets:` list.",
    ...glanceTokenNote(!!i.token),
    '#',
    '# Order: running guests first, then stopped ones, each group by name.',
    '# Containers: every one that is down, then the top N running ones by RAM,',
    '# highest first. Guests removed from Proxmox are not shown.',
    '- type: custom-api',
    '  title: Loghub',
    `  title-url: ${hub}/`,
    ...glanceRequest(`${hub}/api/v1/guests`, token),
    '  options:',
    '    high-pct: 85          # CPU or RAM at or above this turns red',
    '    top: 3                # containers shown per guest, by RAM',
    '  template: |',
    ...indent(GLANCE_TEMPLATE_COMPACT, '    '),
  );
}

export interface ExampleLayout {
  id: GlanceLayout;
  label: string;
  /** One line: what the widget shows. */
  summary: string;
  /** When to pick this layout. */
  when: string;
  blocks: ExampleBlock[];
}

export const GLANCE_LAYOUTS: readonly { id: GlanceLayout; label: string; summary: string; when: string; yaml: (i: ExampleInput) => string }[] = [
  {
    id: 'all',
    label: 'All guests',
    summary: 'One widget: every guest with CPU and RAM bars, its containers listed beneath.',
    when: 'The full picture in one place. Fits a small or a full column.',
    yaml: glanceAllYaml,
  },
  {
    id: 'per-guest',
    label: 'One per guest',
    summary: 'One widget for each guest you pick, its containers in Glance’s docker style.',
    when: 'To spread guests over columns or pages, or to show only some of them.',
    yaml: glanceGuestsYaml,
  },
  {
    id: 'compact',
    label: 'Compact',
    summary: 'One line per guest, then its containers that are down and the top three by RAM.',
    when: 'A narrow (small) column, or many guests at a glance.',
    yaml: glanceCompactYaml,
  },
];

export const isGlanceLayout = (v: unknown): v is GlanceLayout => GLANCE_LAYOUTS.some((l) => l.id === v);

/** One Glance layout's config; `all` when none is given. */
export function glanceYaml(i: ExampleInput, layout: GlanceLayout = 'all'): string {
  return (GLANCE_LAYOUTS.find((l) => l.id === layout) ?? GLANCE_LAYOUTS[0]).yaml(i);
}

export function dashyYaml(i: ExampleInput): string {
  const { hub, token } = parts(i);
  return lines(
    '# conf.yml: a Loghub widget in Dashy (customapi widget).',
    `# ${SCOPE_LINE}`,
    "# useProxy: Dashy's server makes the call, so no allowed origin is needed.",
    "# allowInsecure: true accepts the hub's self-signed certificate (only with",
    "# useProxy). Better: give Dashy the hub's certificate with NODE_EXTRA_CA_CERTS",
    '# and drop allowInsecure.',
    'sections:',
    '  - name: Loghub',
    '    widgets:',
    '      - type: customapi',
    '        useProxy: true',
    '        allowInsecure: true',
    '        options:',
    `          url: ${hub}/api/v1/summary`,
    '          refreshInterval: 30000',
    '          headers:',
    `            Authorization: Bearer ${token}`,
    '          mappings:',
    ...mappings('            '),
  );
}

export function browserFetchJs(i: ExampleInput): string {
  const { hub, token } = parts(i);
  return lines(
    '// From a web page of your own, e.g. one shown in a Homarr iFrame widget.',
    `// ${SCOPE_LINE} Anyone who can open the page can read the token.`,
    '// 1. Add the page\'s origin (such as https://dash.example:3000) under',
    '//    "Allowed widget origins" on this page.',
    "// 2. The browser must trust the hub's certificate: install loghub.crt, or open",
    `//    ${hub} once and accept the warning.`,
    `const res = await fetch('${hub}/api/v1/summary', {`,
    `  headers: { Authorization: 'Bearer ${token}' },`,
    '});',
    "if (!res.ok) throw new Error(`Loghub: ${res.status}`);",
    'const summary = await res.json();',
    'console.log(summary.guests.running, summary.containers.down, summary.errors_1h);',
  );
}

export function prometheusYaml(i: ExampleInput): string {
  const { host, token } = parts(i);
  return lines(
    '# prometheus.yml: scrape Loghub (add the job under scrape_configs).',
    `# ${SCOPE_LINE} Needs the Prometheus endpoint switched on (above).`,
    '# Or keep the token in a file: credentials_file: /etc/prometheus/loghub.token',
    "# insecure_skip_verify: true accepts the hub's self-signed certificate.",
    "# Better: save the hub's certificate and trust that file instead:",
    `#   ${saveCert(host)}`,
    '#   tls_config: { ca_file: loghub.crt, server_name: <a name in it> }',
    "# (the certificate names localhost and the hub's host name, not its IP).",
    'scrape_configs:',
    '  - job_name: loghub',
    '    scheme: https',
    '    metrics_path: /api/v1/metrics',
    '    scrape_interval: 30s',
    '    authorization:',
    '      type: Bearer',
    `      credentials: "${token}"`,
    '    tls_config:',
    '      insecure_skip_verify: true',
    '    static_configs:',
    `      - targets: ["${host}"]`,
  );
}

export function scriptsShell(i: ExampleInput): string {
  const { hub, host, token } = parts(i);
  const auth = '-H "Authorization: Bearer $TOKEN"';
  return lines(
    '# Loghub from a shell, a cron job or a Plasma widget that shows a',
    `# command's output. ${SCOPE_LINE}`,
    "# -k accepts the hub's self-signed certificate. Better: pin its key. Print",
    '# the pin once, then add --pinnedpubkey "sha256//<pin>" next to -k:',
    `#   openssl s_client -connect ${host} </dev/null 2>/dev/null | openssl x509 -pubkey -noout |`,
    '#     openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64',
    `HUB='${hub}'`,
    `TOKEN='${token}'`,
    '',
    '# Counts, highest CPU and RAM, errors in the last hour (JSON).',
    `curl -fsS -k ${auth} "$HUB/api/v1/summary"`,
    '',
    '# One number for a panel (needs jq): running guests.',
    `curl -fsS -k ${auth} "$HUB/api/v1/summary" | jq '.guests.running'`,
    '',
    "# A guest's CPU and RAM over the last 30 minutes (ids from /api/v1/guests).",
    `curl -fsS -k ${auth} "$HUB/api/v1/metrics/history?guest=GUEST_ID&minutes=30"`,
    '',
    '# Live events (server-sent events) until Ctrl+C.',
    `curl -N -sS -k ${auth} "$HUB/api/v1/stream?events=summary,inventory"`,
  );
}

export function buildExamples(i: ExampleInput): Example[] {
  const scope = 'read:metrics' as const;
  const glance: ExampleLayout[] = GLANCE_LAYOUTS.map(({ yaml, ...l }) => ({ ...l, blocks: [{ title: 'glance.yml', code: yaml(i) }] }));
  return [
    {
      id: 'home-assistant',
      label: 'Home Assistant',
      scope,
      lede: 'Five sensors from one request every 30 seconds: running guests, containers down, highest CPU and RAM, errors in the last hour. Restart Home Assistant after adding them.',
      tls: 'The hub’s certificate is self-signed, so verify_ssl is off. Better: put the hub behind a reverse proxy with a trusted certificate and turn verify_ssl back on.',
      blocks: [
        { title: 'configuration.yaml', code: homeAssistantYaml(i) },
        { title: 'secrets.yaml', code: homeAssistantSecrets(i) },
      ],
    },
    {
      id: 'homepage',
      label: 'Homepage',
      scope,
      lede: 'A Loghub tile with the same five figures, refreshed every 30 seconds.',
      tls: 'Homepage calls the hub from its own server and does not check certificates, so the self-signed one works as is. Keep Homepage and the hub on a network you trust.',
      blocks: [{ title: 'services.yaml', code: homepageYaml(i) }],
    },
    {
      id: 'glance',
      label: 'Glance',
      scope,
      lede: 'Live CPU and RAM of your guests and their containers, refreshed every 15 seconds. Pick a layout, then paste it under a column’s widgets in glance.yml.',
      tls: 'Each widget has allow-insecure: true for the hub’s self-signed certificate. Better: give the hub a certificate Glance trusts (your own CA in the Glance container, or a reverse proxy with a real one) and delete that line.',
      blocks: glance[0].blocks,
      layouts: glance,
    },
    {
      id: 'homarr-dashy',
      label: 'Homarr / Dashy',
      scope,
      lede: 'Dashy has a customapi widget that its server fetches for you. Homarr has no widget for any JSON API: show a page of your own in its iFrame widget, using the fetch below. A browser that calls the hub needs that page’s origin in “Allowed widget origins”.',
      tls: 'Dashy: allowInsecure accepts the self-signed certificate (with useProxy). A browser has to trust the certificate itself: install it, or open the hub once and accept the warning.',
      blocks: [
        { title: 'Dashy conf.yml', code: dashyYaml(i) },
        { title: 'Browser fetch', code: browserFetchJs(i) },
      ],
    },
    {
      id: 'prometheus',
      label: 'Prometheus / Grafana',
      scope,
      lede: 'A scrape job for /api/v1/metrics. In Grafana, add that Prometheus as a data source and chart loghub_guest_cpu_percent, loghub_guest_memory_percent, loghub_guest_up, loghub_container_up and loghub_container_log_errors_last_hour.',
      tls: 'insecure_skip_verify accepts the hub’s self-signed certificate. Better: save the certificate (the command is in the comments) and point ca_file at it.',
      blocks: [{ title: 'prometheus.yml', code: prometheusYaml(i) }],
    },
    {
      id: 'scripts',
      label: 'KDE Plasma / scripts',
      scope,
      lede: 'curl for the summary, a guest’s history and the live stream; any Plasma widget that shows a command’s output can run these. A dedicated Loghub Plasma widget comes in phase 9.',
      tls: '-k accepts the hub’s self-signed certificate. Better: pin its key with --pinnedpubkey (the comments show how to print the pin).',
      blocks: [{ title: 'shell', code: scriptsShell(i) }],
    },
  ];
}
