# Deploy-as-code for millwright-broker on Google Cloud Run + Cloud KMS, modeled on Octo STS.

locals {
  kms_key_version_name = "${google_kms_crypto_key.app_signing.id}/cryptoKeyVersions/${var.kms_key_version}"
}

resource "google_project_service" "apis" {
  for_each = toset([
    "cloudkms.googleapis.com",
    "logging.googleapis.com",
    "run.googleapis.com",
  ])

  project            = var.project_id
  service            = each.value
  disable_on_destroy = false
}

# Dedicated least-privilege service account for the Cloud Run service.
resource "google_service_account" "broker" {
  project      = var.project_id
  account_id   = var.service_name
  display_name = "Millwright OIDC Token Broker"
}

# Cloud KMS keyring + asymmetric signing key (import-only so the GitHub App private key never lives in Terraform state or container env).
resource "google_kms_key_ring" "broker" {
  project  = var.project_id
  name     = var.service_name
  location = var.region

  depends_on = [google_project_service.apis]
}

resource "google_kms_crypto_key" "app_signing" {
  name                          = "${var.service_name}-github-app"
  key_ring                      = google_kms_key_ring.broker.id
  purpose                       = "ASYMMETRIC_SIGN"
  import_only                   = true
  skip_initial_version_creation = true

  version_template {
    algorithm        = "RSA_SIGN_PKCS1_2048_SHA256"
    protection_level = "SOFTWARE"
  }

  lifecycle {
    prevent_destroy = true
  }
}

resource "google_kms_crypto_key_iam_member" "broker_signer" {
  crypto_key_id = google_kms_crypto_key.app_signing.id
  role          = "roles/cloudkms.signerVerifier"
  member        = "serviceAccount:${google_service_account.broker.email}"
}

# Cloud Logging bucket and sink dedicated to structured token_mint audit records.
resource "google_logging_project_bucket_config" "audit" {
  project        = var.project_id
  location       = var.region
  bucket_id      = "${var.service_name}-audit"
  retention_days = var.audit_log_bucket_retention_days
  description    = "Audit log for millwright-broker token_mint events."

  depends_on = [google_project_service.apis]
}

resource "google_logging_project_sink" "audit" {
  project                = var.project_id
  name                   = "${var.service_name}-audit-sink"
  destination            = "logging.googleapis.com/${google_logging_project_bucket_config.audit.id}"
  filter                 = "resource.type=\"cloud_run_revision\" AND resource.labels.service_name=\"${var.service_name}\" AND jsonPayload.event=\"token_mint\""
  unique_writer_identity = true
}

resource "google_project_iam_member" "audit_sink_writer" {
  project = var.project_id
  role    = "roles/logging.bucketWriter"
  member  = google_logging_project_sink.audit.writer_identity
}

# Stateless Cloud Run v2 service.
resource "google_cloud_run_v2_service" "broker" {
  project  = var.project_id
  name     = var.service_name
  location = var.region
  ingress  = "INGRESS_TRAFFIC_ALL"

  template {
    service_account = google_service_account.broker.email

    scaling {
      min_instance_count = 0
      max_instance_count = 10
    }

    containers {
      image = var.image

      ports {
        container_port = 8080
      }

      env {
        name  = "GITHUB_APP_ID"
        value = var.github_app_id
      }

      env {
        name  = "BROKER_AUDIENCE"
        value = var.broker_audience
      }

      env {
        name  = "KMS_KEY_VERSION"
        value = local.kms_key_version_name
      }

      env {
        name  = "ALLOWED_ENVIRONMENT"
        value = var.allowed_environment
      }

      startup_probe {
        http_get {
          path = "/healthz"
        }
      }

      liveness_probe {
        http_get {
          path = "/healthz"
        }
      }
    }
  }

  depends_on = [
    google_project_service.apis,
    google_kms_crypto_key_iam_member.broker_signer,
  ]
}

# Public invoke so GitHub Actions runners can POST OIDC tokens to /token.
resource "google_cloud_run_v2_service_iam_member" "public_invoker" {
  project  = var.project_id
  location = var.region
  name     = google_cloud_run_v2_service.broker.name
  role     = "roles/run.invoker"
  member   = "allUsers"
}
