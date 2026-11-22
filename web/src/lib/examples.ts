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

export const TOKEN_PLACEHOLDER = 'YOUR_TOKEN';
/** The `/api/v1/summary` fields every dashboard example shows. */
export const SUMMARY_FIELDS = ['guests.running', 'containers.down', 'cpu_max.pct', 'mem_max.pct', 'errors_1h'] as const;

export interface ExampleInput {
  hubUrl: string;
  token?: string | null;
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
  lang: 'yaml' | 'shell' | 'js';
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
  blocks: ExampleBlock[];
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

const MAPPINGS: [field: string, label: string, peak: boolean][] = [
  ['guests.running', 'Running guests', false],
  ['containers.down', 'Containers down', false],
  ['cpu_max.pct', 'Highest CPU', true],
  ['mem_max.pct', 'Highest RAM', true],
  ['errors_1h', 'Errors last hour', false],
];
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

export function glanceYaml(i: ExampleInput): string {
  const { hub, token } = parts(i);
  const cell = (value: string, label: string, cls = 'color-highlight ') => [
    '      <div>',
    `        <div class="${cls}size-h3">${value}</div>`,
    `        <div class="size-h6">${label}</div>`,
    '      </div>',
  ];
  const pct = (k: string) =>
    `{{ if .JSON.Exists "${k}.pct" }}{{ .JSON.Float "${k}.pct" | printf "%.0f" }}%{{ else }}-{{ end }}`;
  return lines(
    '# glance.yml: a Loghub widget for a column (custom-api widget).',
    `# ${SCOPE_LINE} To keep it out of this file, set LOGHUB_TOKEN in Glance's`,
    '# environment and write the header as: Bearer \\${LOGHUB_TOKEN} (no backslash).',
    "# allow-insecure: true accepts the hub's self-signed certificate. Better: reach",
    '# the hub through a reverse proxy with a trusted certificate and drop it.',
    '- type: custom-api',
    '  title: Loghub',
    `  title-url: ${hub}`,
    '  cache: 1m',
    `  url: ${hub}/api/v1/summary`,
    '  allow-insecure: true',
    '  headers:',
    `    Authorization: Bearer ${token}`,
    '    Accept: application/json',
    '  template: |',
    '    <div class="flex justify-between text-center">',
    ...cell('{{ .JSON.Int "guests.running" }}', 'RUNNING'),
    ...cell(
      '{{ .JSON.Int "containers.down" }}',
      'DOWN',
      '{{ if gt (.JSON.Int "containers.down") 0 }}color-negative {{ end }}',
    ),
    ...cell(pct('cpu_max'), 'TOP CPU'),
    ...cell(pct('mem_max'), 'TOP RAM'),
    ...cell('{{ .JSON.Int "errors_1h" }}', 'ERRORS 1H', ''),
    '    </div>',
  );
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
  return [
    {
      id: 'home-assistant',
      label: 'Home Assistant',
      scope,
      lede: 'Five sensors from one request every 30 seconds: running guests, containers down, highest CPU and RAM, errors in the last hour. Restart Home Assistant after adding them.',
      tls: 'The hub’s certificate is self-signed, so verify_ssl is off. Better: put the hub behind a reverse proxy with a trusted certificate and turn verify_ssl back on.',
      blocks: [
        { title: 'configuration.yaml', lang: 'yaml', code: homeAssistantYaml(i) },
        { title: 'secrets.yaml', lang: 'yaml', code: homeAssistantSecrets(i) },
      ],
    },
    {
      id: 'homepage',
      label: 'Homepage',
      scope,
      lede: 'A Loghub tile with the same five figures, refreshed every 30 seconds.',
      tls: 'Homepage calls the hub from its own server and does not check certificates, so the self-signed one works as is. Keep Homepage and the hub on a network you trust.',
      blocks: [{ title: 'services.yaml', lang: 'yaml', code: homepageYaml(i) }],
    },
    {
      id: 'glance',
      label: 'Glance',
      scope,
      lede: 'A small widget with the five figures; containers down turn red.',
      tls: 'allow-insecure accepts the hub’s self-signed certificate. Better: put the hub behind a reverse proxy with a trusted certificate and drop it.',
      blocks: [{ title: 'glance.yml', lang: 'yaml', code: glanceYaml(i) }],
    },
    {
      id: 'homarr-dashy',
      label: 'Homarr / Dashy',
      scope,
      lede: 'Dashy has a customapi widget that its server fetches for you. Homarr has no widget for any JSON API: show a page of your own in its iFrame widget, using the fetch below. A browser that calls the hub needs that page’s origin in “Allowed widget origins”.',
      tls: 'Dashy: allowInsecure accepts the self-signed certificate (with useProxy). A browser has to trust the certificate itself: install it, or open the hub once and accept the warning.',
      blocks: [
        { title: 'Dashy conf.yml', lang: 'yaml', code: dashyYaml(i) },
        { title: 'Browser fetch', lang: 'js', code: browserFetchJs(i) },
      ],
    },
    {
      id: 'prometheus',
      label: 'Prometheus / Grafana',
      scope,
      lede: 'A scrape job for /api/v1/metrics. In Grafana, add that Prometheus as a data source and chart loghub_guest_cpu_percent, loghub_guest_memory_percent, loghub_guest_up, loghub_container_up and loghub_container_log_errors_last_hour.',
      tls: 'insecure_skip_verify accepts the hub’s self-signed certificate. Better: save the certificate (the command is in the comments) and point ca_file at it.',
      blocks: [{ title: 'prometheus.yml', lang: 'yaml', code: prometheusYaml(i) }],
    },
    {
      id: 'scripts',
      label: 'KDE Plasma / scripts',
      scope,
      lede: 'curl for the summary, a guest’s history and the live stream; any Plasma widget that shows a command’s output can run these. A dedicated Loghub Plasma widget comes in phase 9.',
      tls: '-k accepts the hub’s self-signed certificate. Better: pin its key with --pinnedpubkey (the comments show how to print the pin).',
      blocks: [{ title: 'shell', lang: 'shell', code: scriptsShell(i) }],
    },
  ];
}
