/**
 * The Go templates of the three Glance widgets on the API page (see
 * glanceYaml in examples.ts), as designed and checked in Glance v0.8.8.
 * Kept verbatim, without the 4-space indent they get under `template: |`.
 * None of them may contain a dollar sign followed by a brace: Glance
 * expands that everywhere in glance.yml.
 */

export const GLANCE_TEMPLATE_ALL = `{{- define "pct" -}}
  {{- if lt . 9.95 }}{{ printf "%.1f" . }}{{ else }}{{ printf "%.0f" . }}{{ end -}}
{{- end -}}

{{- $high := .Options.FloatOr "high-pct" 85.0 -}}
{{- $collapse := .Options.IntOr "collapse-after" 6 -}}

{{- if ne .Response.StatusCode 200 }}
  <p class="color-negative">
    {{- if eq .Response.StatusCode 401 }}Loghub rejected the token (401). Create a token with the read:metrics scope in Loghub and put it in this widget's Authorization header.
    {{- else if eq .Response.StatusCode 403 }}This token cannot read metrics (403). Give it the read:metrics scope.
    {{- else }}Loghub answered {{ .Response.Status }}.{{ end -}}
  </p>
{{- else if eq (len (.JSON.Array "guests")) 0 }}
  <p>No guests yet. Add a Proxmox node or a standalone collector in Loghub.</p>
{{- else }}
<ul class="list list-gap-24 list-with-separator">
  {{- range $pass := 2 }}
  {{- range sortByString "name" "asc" ($.JSON.Array "guests") }}
  {{- $running := eq (.String "status") "running" }}
  {{- if and (not (.Bool "removed")) (eq $running (eq $pass 0)) }}
  {{- $has := .Exists "metrics.cpu_pct" }}
  {{- $stale := .Bool "metrics.stale" }}
  {{- $cpu := .Float "metrics.cpu_pct" }}
  {{- $mem := .Float "metrics.mem_pct" }}
  {{- $collector := .Exists "collector.id" }}
  <li>
    <div class="server">
      <div class="server-info">
        <div class="server-details">
          <div class="color-highlight size-h3 text-truncate">{{ .String "name" }}</div>
          <ul class="list-horizontal-text">
            {{- $kind := .String "kind" }}
            <li>{{ if eq $kind "qemu" }}VM {{ .Int "vmid" }}{{ else if eq $kind "lxc" }}LXC {{ .Int "vmid" }}{{ else }}host{{ end }}</li>
            {{- if .String "node" }}<li>{{ .String "node" }}</li>{{ end }}
            {{- if not $running }}<li>{{ .String "status" }}</li>
            {{- else if not $has }}<li>no data yet</li>
            {{- else if $stale }}<li class="color-negative">stale, <span {{ printf "%d" (div (.Int "metrics.ts_ms") 1000) | parseTime "unix" | toRelativeTime }}></span> old</li>{{ end }}
            {{- if and $collector (not (.Bool "collector.online")) }}<li class="color-negative">collector offline</li>{{ end }}
          </ul>
        </div>
      </div>
      <div class="server-stats">
        {{- range $i := 2 }}
        {{- $v := $cpu }}{{ if eq $i 1 }}{{ $v = $mem }}{{ end }}
        {{- $isHigh := and $has (not $stale) (ge $v $high) }}
        <div class="flex-1{{ if or (not $has) $stale }} server-stat-unavailable{{ end }}">
          <div class="flex justify-between items-end size-h5">
            <div>{{ if eq $i 0 }}CPU{{ else }}RAM{{ end }}</div>
            <div class="{{ if $isHigh }}color-negative{{ else }}color-highlight{{ end }} text-very-compact">{{ if $has }}{{ template "pct" $v }} <span class="color-base">%</span>{{ else }}n/a{{ end }}</div>
          </div>
          <div class="progress-bar">
            {{- if $has }}<div class="progress-value{{ if $isHigh }} progress-value-notice{{ end }}" style="--percent: {{ $v }}"></div>{{ end }}
          </div>
        </div>
        {{- end }}
      </div>
    </div>

    {{- $sources := .Array "sources" }}
    {{- if and $running (not $collector) }}
    <p class="size-h5 margin-top-10">No collector: Proxmox figures only.</p>
    {{- else if $sources }}
    {{- $down := 0 }}
    {{- range $sources }}{{ if ne (.String "state") "running" }}{{ $down = add $down 1 }}{{ end }}{{ end }}
    <div class="flex gap-5 size-h6 uppercase color-subdue margin-top-15">
      <div class="grow">{{ len $sources }} container{{ if ne (len $sources) 1 }}s{{ end }}{{ if $down }}, <span class="color-negative">{{ $down }} down</span>{{ end }}</div>
      <div class="shrink-0 text-right" style="width: 6ch">CPU</div>
      <div class="shrink-0 text-right" style="width: 6ch">RAM</div>
    </div>
    <ul class="list list-gap-4 margin-top-5 collapsible-container" data-collapse-after="{{ $collapse }}">
      {{- range $cpass := 2 }}
      {{- range sortByFloat "metrics.mem_pct" "desc" $sources }}
      {{- $state := .String "state" }}
      {{- if eq (eq $state "running") (eq $cpass 1) }}
      {{- $chas := .Exists "metrics.cpu_pct" }}
      {{- $cstale := .Bool "metrics.stale" }}
      <li class="flex gap-5">
        <div class="min-width-0 text-truncate {{ if eq $state "running" }}color-highlight{{ else }}color-base{{ end }}">{{ .String "name" }}</div>
        <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
        {{- if ne $state "running" }}
        <div class="shrink-0 text-right {{ if or (eq $state "exited") (eq $state "restarting") }}color-negative{{ else }}color-subdue{{ end }}">{{ $state }}</div>
        {{- else if not $chas }}
        <div class="shrink-0 text-right color-subdue">no data</div>
        {{- else }}
        {{- $c := .Float "metrics.cpu_pct" }}{{ $m := .Float "metrics.mem_pct" }}
        <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $c $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $c }} <span class="color-subdue">%</span></div>
        <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $m $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $m }} <span class="color-subdue">%</span></div>
        {{- end }}
      </li>
      {{- end }}
      {{- end }}
      {{- end }}
    </ul>
    {{- else if $running }}
    <p class="size-h5 margin-top-10">No containers on this guest.</p>
    {{- end }}
  </li>
  {{- end }}
  {{- end }}
  {{- end }}
</ul>
{{- end }}
`;

export const GLANCE_TEMPLATE_GUEST = `{{- define "pct" -}}
  {{- if lt . 9.95 }}{{ printf "%.1f" . }}{{ else }}{{ printf "%.0f" . }}{{ end -}}
{{- end -}}

{{- $high := .Options.FloatOr "high-pct" 85.0 -}}

{{- if ne .Response.StatusCode 200 }}
  <p class="color-negative">
    {{- if eq .Response.StatusCode 401 }}Loghub rejected the token (401). Create a token with the read:metrics scope in Loghub and put it in this widget's Authorization header.
    {{- else if eq .Response.StatusCode 403 }}This token cannot read metrics (403). Give it the read:metrics scope.
    {{- else if eq .Response.StatusCode 404 }}Loghub has no guest with this id (404). Copy the id from /api/v1/guests into this widget's URL.
    {{- else }}Loghub answered {{ .Response.Status }}.{{ end -}}
  </p>
{{- else }}
{{- $g := .JSON }}
{{- $running := eq ($g.String "status") "running" }}
{{- $has := $g.Exists "metrics.cpu_pct" }}
{{- $stale := $g.Bool "metrics.stale" }}
{{- $cpu := $g.Float "metrics.cpu_pct" }}
{{- $mem := $g.Float "metrics.mem_pct" }}
{{- $collector := $g.Exists "collector.id" }}
{{- $kind := $g.String "kind" }}
<div class="server">
  <div class="server-info">
    <div class="server-details">
      <div class="color-highlight size-h4 text-truncate">
        {{- if eq $kind "qemu" }}VM {{ $g.Int "vmid" }}{{ else if eq $kind "lxc" }}LXC {{ $g.Int "vmid" }}{{ else }}Standalone host{{ end }}
        {{- if $g.String "node" }} on {{ $g.String "node" }}{{ end -}}
      </div>
      <ul class="list-horizontal-text">
        {{- if $g.Bool "removed" }}<li class="color-negative">removed from Proxmox</li>
        {{- else if not $running }}<li>{{ $g.String "status" }}</li>
        {{- else if not $has }}<li>running, no data yet</li>
        {{- else if $stale }}<li class="color-negative">stale, <span {{ printf "%d" (div ($g.Int "metrics.ts_ms") 1000) | parseTime "unix" | toRelativeTime }}></span> old</li>
        {{- else }}<li>running</li>{{ end }}
        {{- if not $collector }}<li>no collector</li>
        {{- else if not ($g.Bool "collector.online") }}<li class="color-negative">collector offline</li>{{ end }}
      </ul>
    </div>
  </div>
  <div class="server-stats">
    {{- range $i := 2 }}
    {{- $v := $cpu }}{{ if eq $i 1 }}{{ $v = $mem }}{{ end }}
    {{- $isHigh := and $has (not $stale) (ge $v $high) }}
    <div class="flex-1{{ if or (not $has) $stale }} server-stat-unavailable{{ end }}">
      <div class="flex justify-between items-end size-h5">
        <div>{{ if eq $i 0 }}CPU{{ else }}RAM{{ end }}</div>
        <div class="{{ if $isHigh }}color-negative{{ else }}color-highlight{{ end }} text-very-compact">{{ if $has }}{{ template "pct" $v }} <span class="color-base">%</span>{{ else }}n/a{{ end }}</div>
      </div>
      <div class="progress-bar">
        {{- if $has }}<div class="progress-value{{ if $isHigh }} progress-value-notice{{ end }}" style="--percent: {{ $v }}"></div>{{ end }}
      </div>
    </div>
    {{- end }}
  </div>
</div>

{{- $sources := $g.Array "sources" }}
{{- if and $running (not $collector) }}
<p class="size-h5 margin-top-15">Proxmox figures only. Install the Loghub collector on this guest to see its containers.</p>
{{- else if $sources }}
{{- $down := 0 }}
{{- range $sources }}{{ if ne (.String "state") "running" }}{{ $down = add $down 1 }}{{ end }}{{ end }}
<div class="size-h6 uppercase color-subdue margin-top-20 margin-bottom-10">
  {{- len $sources }} container{{ if ne (len $sources) 1 }}s{{ end }}{{ if $down }}, <span class="color-negative">{{ $down }} down</span>{{ end -}}
</div>
<ul class="dynamic-columns list-gap-20 list-with-separator">
  {{- range $pass := 2 }}
  {{- range sortByFloat "metrics.mem_pct" "desc" $sources }}
  {{- $state := .String "state" }}
  {{- if eq (eq $state "running") (eq $pass 1) }}
  {{- $chas := .Exists "metrics.cpu_pct" }}
  {{- $cstale := .Bool "metrics.stale" }}
  {{- $c := .Float "metrics.cpu_pct" }}{{ $m := .Float "metrics.mem_pct" }}
  {{- $bad := or (eq $state "exited") (eq $state "restarting") }}
  {{- $hot := and $chas (not $cstale) (or (ge $c $high) (ge $m $high)) }}
  <li class="flex items-center gap-15">
    <div class="min-width-0 grow">
      <div class="color-highlight text-truncate size-title-dynamic">{{ .String "name" }}</div>
      {{- if ne $state "running" }}
      <div class="{{ if $bad }}color-negative{{ else }}color-subdue{{ end }}">{{ $state }}</div>
      {{- else if not $chas }}
      <div class="color-subdue">running, no data yet</div>
      {{- else }}
      <ul class="list-horizontal-text text-very-compact{{ if $cstale }} color-subdue{{ end }}">
        <li{{ if and (not $cstale) (ge $c $high) }} class="color-negative"{{ end }}>CPU {{ template "pct" $c }} %</li>
        <li{{ if and (not $cstale) (ge $m $high) }} class="color-negative"{{ end }}>RAM {{ template "pct" $m }} %</li>
        {{- if $cstale }}<li>stale</li>{{ end }}
      </ul>
      {{- end }}
    </div>
    <div class="shrink-0" title="{{ $state }}" aria-label="{{ $state }}">
      {{- if or $bad $hot }}
      <svg class="docker-container-status-icon" fill="var(--color-negative)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M8.485 2.495c.673-1.167 2.357-1.167 3.03 0l6.28 10.875c.673 1.167-.17 2.625-1.516 2.625H3.72c-1.347 0-2.189-1.458-1.515-2.625L8.485 2.495ZM10 5a.75.75 0 0 1 .75.75v3.5a.75.75 0 0 1-1.5 0v-3.5A.75.75 0 0 1 10 5Zm0 9a1 1 0 1 0 0-2 1 1 0 0 0 0 2Z" clip-rule="evenodd" /></svg>
      {{- else if eq $state "running" }}
      <svg class="docker-container-status-icon" fill="var(--color-positive)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M10 18a8 8 0 1 0 0-16 8 8 0 0 0 0 16Zm3.857-9.809a.75.75 0 0 0-1.214-.882l-3.483 4.79-1.88-1.88a.75.75 0 1 0-1.06 1.061l2.5 2.5a.75.75 0 0 0 1.137-.089l4-5.5Z" clip-rule="evenodd" /></svg>
      {{- else if eq $state "paused" }}
      <svg class="docker-container-status-icon" fill="var(--color-text-base)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M2 10a8 8 0 1 1 16 0 8 8 0 0 1-16 0Zm5-2.25A.75.75 0 0 1 7.75 7h.5a.75.75 0 0 1 .75.75v4.5a.75.75 0 0 1-.75.75h-.5a.75.75 0 0 1-.75-.75v-4.5Zm4 0a.75.75 0 0 1 .75-.75h.5a.75.75 0 0 1 .75.75v4.5a.75.75 0 0 1-.75.75h-.5a.75.75 0 0 1-.75-.75v-4.5Z" clip-rule="evenodd" /></svg>
      {{- else }}
      <svg class="docker-container-status-icon" fill="var(--color-text-base)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M18 10a8 8 0 1 1-16 0 8 8 0 0 1 16 0ZM8.94 6.94a.75.75 0 1 1-1.061-1.061 3 3 0 1 1 2.871 5.026v.345a.75.75 0 0 1-1.5 0v-.5c0-.72.57-1.172 1.081-1.287A1.5 1.5 0 1 0 8.94 6.94ZM10 15a1 1 0 1 0 0-2 1 1 0 0 0 0 2Z" clip-rule="evenodd" /></svg>
      {{- end }}
    </div>
  </li>
  {{- end }}
  {{- end }}
  {{- end }}
</ul>
{{- else if $running }}
<p class="size-h5 margin-top-15">No containers on this guest.</p>
{{- end }}
{{- end }}
`;

export const GLANCE_TEMPLATE_COMPACT = `{{- define "pct" -}}
  {{- if lt . 9.95 }}{{ printf "%.1f" . }}{{ else }}{{ printf "%.0f" . }}{{ end -}}
{{- end -}}

{{- $high := .Options.FloatOr "high-pct" 85.0 -}}
{{- $top := .Options.IntOr "top" 3 -}}

{{- if ne .Response.StatusCode 200 }}
  <p class="color-negative">
    {{- if eq .Response.StatusCode 401 }}Loghub rejected the token (401). Create a token with the read:metrics scope in Loghub and put it in this widget's Authorization header.
    {{- else if eq .Response.StatusCode 403 }}This token cannot read metrics (403). Give it the read:metrics scope.
    {{- else }}Loghub answered {{ .Response.Status }}.{{ end -}}
  </p>
{{- else if eq (len (.JSON.Array "guests")) 0 }}
  <p>No guests yet. Add a Proxmox node or a standalone collector in Loghub.</p>
{{- else }}
<div class="flex gap-5 size-h6 uppercase color-subdue margin-bottom-7">
  <div class="grow">Guest</div>
  <div class="shrink-0 text-right" style="width: 6ch">CPU</div>
  <div class="shrink-0 text-right" style="width: 6ch">RAM</div>
</div>
<ul class="list list-gap-10 list-with-separator">
  {{- range $pass := 2 }}
  {{- range sortByString "name" "asc" ($.JSON.Array "guests") }}
  {{- $running := eq (.String "status") "running" }}
  {{- if and (not (.Bool "removed")) (eq $running (eq $pass 0)) }}
  {{- $has := .Exists "metrics.cpu_pct" }}
  {{- $stale := .Bool "metrics.stale" }}
  {{- $cpu := .Float "metrics.cpu_pct" }}
  {{- $mem := .Float "metrics.mem_pct" }}
  {{- $collector := .Exists "collector.id" }}
  <li>
    <div class="flex gap-5">
      <div class="min-width-0 text-truncate {{ if $running }}color-highlight{{ else }}color-base{{ end }}">{{ .String "name" }}</div>
      <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
      {{- if not $running }}
      <div class="shrink-0 text-right color-subdue">{{ .String "status" }}</div>
      {{- else if not $has }}
      <div class="shrink-0 text-right color-subdue">no data</div>
      {{- else }}
      <div class="shrink-0 text-right text-very-compact {{ if $stale }}color-subdue{{ else if ge $cpu $high }}color-negative{{ else }}color-highlight{{ end }}" style="width: 6ch">{{ template "pct" $cpu }} <span class="color-subdue">%</span></div>
      <div class="shrink-0 text-right text-very-compact {{ if $stale }}color-subdue{{ else if ge $mem $high }}color-negative{{ else }}color-highlight{{ end }}" style="width: 6ch">{{ template "pct" $mem }} <span class="color-subdue">%</span></div>
      {{- end }}
    </div>
    {{- if $running }}
    {{- $sources := .Array "sources" }}
    <ul class="list list-gap-2 size-h5 margin-top-3" style="padding-left: 1.2rem">
      {{- if and $has $stale }}
      <li class="color-negative">stale, <span {{ printf "%d" (div (.Int "metrics.ts_ms") 1000) | parseTime "unix" | toRelativeTime }}></span> old</li>
      {{- end }}
      {{- if not $collector }}
      <li class="color-subdue">no collector, Proxmox figures only</li>
      {{- else if not (.Bool "collector.online") }}
      <li class="color-negative">collector offline</li>
      {{- end }}
      {{- range $sources }}
      {{- $state := .String "state" }}
      {{- if ne $state "running" }}
      <li class="flex gap-5">
        <div class="min-width-0 text-truncate">{{ .String "name" }}</div>
        <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
        <div class="shrink-0 text-right {{ if or (eq $state "exited") (eq $state "restarting") }}color-negative{{ else }}color-subdue{{ end }}">{{ $state }}</div>
      </li>
      {{- end }}
      {{- end }}
      {{- $shown := 0 }}{{ $more := 0 }}
      {{- range sortByFloat "metrics.mem_pct" "desc" $sources }}
      {{- if eq (.String "state") "running" }}
      {{- if lt $shown $top }}
      {{- $shown = add $shown 1 }}
      {{- $chas := .Exists "metrics.cpu_pct" }}
      {{- $cstale := .Bool "metrics.stale" }}
      {{- $c := .Float "metrics.cpu_pct" }}{{ $m := .Float "metrics.mem_pct" }}
      <li class="flex gap-5">
        <div class="min-width-0 text-truncate">{{ .String "name" }}</div>
        <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
        {{- if not $chas }}
        <div class="shrink-0 text-right color-subdue">no data</div>
        {{- else }}
        <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $c $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $c }} <span class="color-subdue">%</span></div>
        <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $m $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $m }} <span class="color-subdue">%</span></div>
        {{- end }}
      </li>
      {{- else }}{{ $more = add $more 1 }}{{ end }}
      {{- end }}
      {{- end }}
      {{- if $more }}
      <li class="color-subdue">+{{ $more }} more running</li>
      {{- end }}
      {{- if and $collector (eq (len $sources) 0) }}
      <li class="color-subdue">no containers</li>
      {{- end }}
    </ul>
    {{- end }}
  </li>
  {{- end }}
  {{- end }}
  {{- end }}
</ul>
{{- end }}
`;
