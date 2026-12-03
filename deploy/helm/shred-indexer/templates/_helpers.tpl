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
