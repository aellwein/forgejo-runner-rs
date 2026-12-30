{{/* Chart name, truncated to the 63 characters Kubernetes allows. */}}
{{- define "forgejo-runner-rs.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/* Release-scoped name: <release>-<chart>, unless the release name already contains the chart name. */}}
{{- define "forgejo-runner-rs.fullname" -}}
{{- if contains .Chart.Name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}

{{- define "forgejo-runner-rs.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{ include "forgejo-runner-rs.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{- define "forgejo-runner-rs.selectorLabels" -}}
app.kubernetes.io/name: {{ include "forgejo-runner-rs.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/* docker or podman. Fails on anything else. */}}
{{- define "forgejo-runner-rs.engine" -}}
{{- if not (has .Values.engine.type (list "docker" "podman")) }}
{{- fail (printf "engine.type is docker or podman, not %q" (toString .Values.engine.type)) }}
{{- end -}}
{{ .Values.engine.type }}
{{- end }}

{{- define "forgejo-runner-rs.engineImage" -}}
{{- $image := (get .Values.engine (include "forgejo-runner-rs.engine" .)).image -}}
image: "{{ $image.repository }}:{{ $image.tag }}"
imagePullPolicy: {{ $image.pullPolicy }}
{{- end }}
