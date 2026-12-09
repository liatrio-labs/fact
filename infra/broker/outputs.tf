output "service_url" {
  description = "Cloud Run HTTPS URL for millwright-broker."
  value       = google_cloud_run_v2_service.broker.uri
}

output "service_account_email" {
  description = "Service account email running millwright-broker."
  value       = google_service_account.broker.email
}

output "kms_key_id" {
  description = "Cloud KMS CryptoKey resource ID for importing the GitHub App private key."
  value       = google_kms_crypto_key.app_signing.id
}

output "kms_key_version_name" {
  description = "Full CryptoKeyVersion resource name configured on Cloud Run."
  value       = local.kms_key_version_name
}
