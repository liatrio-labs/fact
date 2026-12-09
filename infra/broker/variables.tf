variable "project_id" {
  description = "GCP project ID where millwright-broker runs."
  type        = string
}

variable "region" {
  description = "GCP region for Cloud Run and Cloud KMS."
  type        = string
  default     = "us-central1"
}

variable "service_name" {
  description = "Cloud Run service name."
  type        = string
  default     = "millwright-broker"
}

variable "image" {
  description = "Container image digest for millwright-broker (built from infra/broker/Dockerfile)."
  type        = string
}

variable "github_app_id" {
  description = "Numeric GitHub App ID for the millwright app."
  type        = string
}

variable "broker_audience" {
  description = "Canonical broker URL enforced as the OIDC aud claim (e.g. https://broker.millwright.liatr.io)."
  type        = string
}

variable "kms_key_version" {
  description = "Imported Cloud KMS CryptoKeyVersion number (e.g. 1) after running the key import job."
  type        = string
  default     = "1"
}

variable "allowed_environment" {
  description = "GitHub deployment environment required in OIDC tokens."
  type        = string
  default     = "mw-agents"
}

variable "audit_log_bucket_retention_days" {
  description = "Retention period in days for the Cloud Logging audit bucket."
  type        = number
  default     = 365
}
