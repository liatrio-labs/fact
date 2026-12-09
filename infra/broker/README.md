# `millwright-broker` deployment (OpenTofu / Terraform)

This module deploys the stateless `millwright-broker` OIDC token broker on Google Cloud Run with the GitHub App private key held inside Google Cloud KMS (`RSA_SIGN_PKCS1_2048_SHA256`), modeled on [Octo STS](https://github.com/octo-sts/app).

## Resources provisioned

- Dedicated Cloud Run service account (`roles/cloudkms.signerVerifier` only).
- Cloud KMS key ring and `import_only` asymmetric signing key (`RSA_SIGN_PKCS1_2048_SHA256`).
- Cloud Logging bucket and sink capturing `jsonPayload.event="token_mint"` audit logs.
- Cloud Run v2 service serving `GET /healthz` and `POST /token`.

## Deployment steps

1. Build and push the container image from the repository root:

```sh
docker build -f infra/broker/Dockerfile -t <REGION>-docker.pkg.dev/<PROJECT_ID>/millwright/millwright-broker:<TAG> .
docker push <REGION>-docker.pkg.dev/<PROJECT_ID>/millwright/millwright-broker:<TAG>
```

2. Create the KMS key ring and import-only key first (or apply once with `kms_key_version = "1"`), then import the GitHub App's RSA private key PEM into Cloud KMS following Google Cloud's [asymmetric key import](https://cloud.google.com/kms/docs/importing-a-key) workflow:

```sh
# Convert GitHub's PKCS#1 PEM to PKCS#8 DER
openssl pkcs8 -topk8 -nocrypt -inform PEM -outform DER -in millwright.private-key.pem -out millwright.pkcs8.der

# Create a Cloud KMS import job and import the key
gcloud kms import-jobs create millwright-import \
  --location=<REGION> \
  --keyring=millwright-broker \
  --import-method=rsa-oaep-3072-sha1-aes-256 \
  --protection-level=software

gcloud kms keys versions import \
  --import-job=millwright-import \
  --location=<REGION> \
  --keyring=millwright-broker \
  --key=millwright-broker-github-app \
  --algorithm=rsa-sign-pkcs1-2048-sha256 \
  --target-key-file=millwright.pkcs8.der

# Shred local copies of the private key immediately after verifying the import
rm -f millwright.private-key.pem millwright.pkcs8.der
```

3. Apply with OpenTofu:

```sh
tofu init
tofu plan \
  -var="project_id=<PROJECT_ID>" \
  -var="image=<REGION>-docker.pkg.dev/<PROJECT_ID>/millwright/millwright-broker@sha256:<DIGEST>" \
  -var="github_app_id=<GITHUB_APP_ID>" \
  -var="broker_audience=https://broker.millwright.liatr.io"
tofu apply
```

4. Map your custom domain (e.g. `broker.millwright.liatr.io`) to the Cloud Run service and verify `GET https://broker.millwright.liatr.io/healthz` returns `{"status":"ok"}`.
