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
