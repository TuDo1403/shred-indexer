{{/*
Inject env vars into a container: the same helper as the bridge's `helm-common-chart` (v0.1.7), so that `env` in
the values reads the same here, with `from: secret:<name>` and `from: configmap:<name>` available.
*/}}
{{- define "envvar_inject" -}}
{{- range .env }}
- name: {{ .name }}
  {{- if .from }}
    {{- $from := split ":" .from }}
    {{- if eq $from._0 "configmap" }}
  valueFrom:
    configMapKeyRef:
      name: {{ $from._1 | default "common-config" }}
      key: {{ .value | quote -}}
    {{- else if eq $from._0 "secret" }}
  valueFrom:
    secretKeyRef:
      name: {{ $from._1 | default "common-secret" }}
      key: {{ .value | default .name | quote -}}
    {{- end }}
  {{- else }}
  value: {{ .value | quote -}}
  {{- end }}
{{- end }}
{{- end -}}

{{/*
The port the `index` container serves its counters on: the values file's alone (`indexSidecar.metricsPort`, in
values.mainnet.yaml, which the owner keeps in argocd), with no default here. Rendering fails with this message when a
values file leaves it out while the sidecar is on.
*/}}
{{- define "index_metrics_port" -}}
{{- required "indexSidecar.metricsPort is not set: it belongs in values.mainnet.yaml, which the owner keeps in argocd" .Values.indexSidecar.metricsPort -}}
{{- end -}}

{{/*
The ports the indexer serves and the name of the first, which the probes, the Service and the ServiceMonitor use: the values
file's alone (`ports.metrics`, `ports.metricsName` and `ports.api`, in values.mainnet.yaml, which the owner keeps in
argocd), with no default here. The process's LISTEN__METRICS and API__LISTEN are rendered from them too, and are not in
`env`. Rendering fails with these messages when a values file leaves one out.
*/}}
{{- define "metrics_port" -}}
{{- required "ports.metrics is not set: it belongs in values.mainnet.yaml, which the owner keeps in argocd" (default (dict) .Values.ports).metrics -}}
{{- end -}}
{{- define "metrics_port_name" -}}
{{- required "ports.metricsName is not set: it belongs in values.mainnet.yaml, which the owner keeps in argocd" (default (dict) .Values.ports).metricsName -}}
{{- end -}}
{{- define "api_port" -}}
{{- required "ports.api is not set: it belongs in values.mainnet.yaml, which the owner keeps in argocd" (default (dict) .Values.ports).api -}}
{{- end -}}
{{/* The API port's name, written once for the Service's port and target and the container's port (no values key). */}}
{{- define "api_port_name" -}}api{{- end -}}
{{/*
The `owner` label of the Service and the StatefulSet: the values file's alone (`owner`, in values.mainnet.yaml, which the
owner keeps in argocd), with no default here: a default would label a pod nobody owns without a word. Rendering fails with
this message when a values file leaves it out.
*/}}
{{- define "owner" -}}
{{- required "owner is not set: it belongs in values.mainnet.yaml, which the owner keeps in argocd" .Values.owner -}}
{{- end -}}

{{/*
The `index` container's metrics port name, written once for the container's port, the Service's port and target and the
ServiceMonitor's second endpoint (no values key: the name is not the owner's to set, and a copy that differs leaves the
builder unscraped with no alert).
*/}}
{{- define "index_metrics_port_name" -}}index-metric{{- end -}}

{{/*
Where the indexer keeps its data (`DATA__DIR`), for the three places that must agree with it: the indexer's volume mount,
the `index` container's volume mount and its `--log`, which is this directory plus `/log`. The `env` entry of that name
in the values file, which the owner keeps in argocd, is the one place it is written: there is no default and no key of
its own here, and it is a `value`, not a `from:` (the template cannot read a secret or a config map). Rendering fails with
these messages when a values file leaves it out or gives it by `from:`. With a `--log` that is not the
indexer's, the `index` container waits for ever for a log that is never opened (IndexStalled pages it), and a mount that
is not `DATA__DIR` puts the state off the volume, lost at the pod's restart.
*/}}
{{- define "data_dir" -}}
{{- $dir := "" -}}
{{- range .Values.env }}{{ if eq .name "DATA__DIR" }}{{ if .from }}{{ fail "env DATA__DIR is given by `from:`, which names a secret or a config map key, not a path: write the path as its `value`, since the volume mounts and the index container's --log are rendered from it" }}{{ end }}{{ $dir = .value }}{{ end }}{{ end -}}
{{- required "env has no DATA__DIR entry: it is where the indexer writes, and the volume is mounted there; it belongs in values.mainnet.yaml, which the owner keeps in argocd" $dir -}}
{{- end -}}

{{/*
How often and where the ServiceMonitor scrapes, for both endpoints: the values file's alone
(`serviceMonitor.endpoint.interval` and `.path`, in values.mainnet.yaml, which the owner keeps in argocd), with no default
here. Rendering fails with these messages when a values file leaves one out while there is a ServiceMonitor.
*/}}
{{- define "monitor_interval" -}}
{{- required "serviceMonitor.endpoint.interval is not set: it belongs in values.mainnet.yaml, which the owner keeps in argocd" .Values.serviceMonitor.endpoint.interval -}}
{{- end -}}
{{- define "monitor_path" -}}
{{- required "serviceMonitor.endpoint.path is not set: it belongs in values.mainnet.yaml, which the owner keeps in argocd" .Values.serviceMonitor.endpoint.path -}}
{{- end -}}

{{/*
The pull policy of both containers, written once. The values file may set `imagePullPolicy`; with none, a tag the node
has is not pulled again.
*/}}
{{- define "image_pull_policy" -}}{{ .Values.imagePullPolicy | default "IfNotPresent" }}{{- end -}}
