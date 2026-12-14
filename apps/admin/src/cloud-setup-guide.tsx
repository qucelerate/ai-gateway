import React from 'react';
import { CopyButton, Message } from './ui';

/** A cloud whose connection needs the gateway's own identity in it. */
export type IdentityCloud = 'aws' | 'azure' | 'google';

const names: Record<IdentityCloud, string> = { aws: 'AWS', azure: 'Azure', google: 'Google Cloud' };

/** In the tenant's words: what the gateway signs in as, and what they trust. */
const why: Record<IdentityCloud, string> = {
  aws: 'Connecting AWS needs no key: you create a role in your AWS account that trusts the gateway’s own AWS identity, and the gateway signs in through that role. This gateway has no AWS identity for your role to trust yet.',
  azure: 'Connecting Azure needs no key: your directory’s administrator consents to the gateway’s own Microsoft Entra app and grants it a role on your Azure OpenAI or AI Foundry resource. This gateway has no Entra app for you to consent to yet.',
  google: 'Connecting Google Cloud needs no key: you create a service account in your project and let the gateway’s own Google service account act as it. This gateway has no Google service account for you to trust yet.',
};

/**
 * What a cloud the gateway has no identity in needs, instead of a connect
 * wizard: for a deployment admin, the operator's one-time steps
 * (docs/operations.md, "Onboarding tenants' clouds"); for anyone else, that
 * the operator enables the cloud first, without settings' names.
 */
export function CloudSetupGuide({ cloud, deploymentAdmin }: { cloud: IdentityCloud; deploymentAdmin: boolean }) {
  return (
    <section className="connect-step cloud-setup-guide" aria-label={`Set up ${names[cloud]} on this gateway`}>
      <h3>{names[cloud]} is not set up on this gateway yet</h3>
      <p className="muted">{why[cloud]}</p>
      {deploymentAdmin
        ? <OperatorSteps cloud={cloud} />
        : (
          <Message kind="info" title="The gateway’s operator has to enable this first">
            Ask the people who run this gateway to set up {names[cloud]} for organizations to connect. It is done once, for every organization on the gateway. Once it is, this card opens the steps for your own {cloud === 'aws' ? 'account' : cloud === 'azure' ? 'directory' : 'project'}. Until then you can connect Anthropic, OpenAI or an OpenAI-compatible endpoint.
          </Message>
        )}
    </section>
  );
}

function OperatorSteps({ cloud }: { cloud: IdentityCloud }) {
  return (
    <>
      <p>
        You administer this deployment, so here is the operator’s side. Whoever runs the gateway’s servers does it once: it gives the gateway an identity in {names[cloud]}, names it in the gateway’s settings, and every organization can then connect its own {names[cloud]} without a key.
      </p>
      {cloud === 'aws' && <AwsSteps />}
      {cloud === 'azure' && <AzureSteps />}
      {cloud === 'google' && <GoogleSteps />}
      <p>
        <strong>Then restart or redeploy the gateway.</strong> Settings are read at start; a malformed value stops it from starting, with the setting named in its log. Once it runs with them, this card opens the connection steps instead of this page.
      </p>
      <p className="muted">The operations guide has the details, under “Onboarding tenants’ clouds”.</p>
    </>
  );
}

function Commands({ label, text }: { label: string; text: string }) {
  return (
    <div className="scripts">
      <pre className="script" aria-label={label}><code>{text}</code></pre>
      <div className="row-actions"><CopyButton text={text} label={`Copy the ${label}`} /></div>
    </div>
  );
}

function AwsSteps() {
  return (
    <ol className="setup-steps">
      <li>
        <strong>The gateway’s AWS identity.</strong> Tenants’ roles trust the IAM role the gateway runs as (its ECS task role, EKS service account role or EC2 instance profile role), or an IAM user. Its ARN is printed by this, run with the gateway’s credentials. An assumed role prints as <code>arn:aws:sts::123456789012:assumed-role/NAME/SESSION</code>: use the role’s own ARN, <code>arn:aws:iam::123456789012:role/NAME</code>.
        <Commands label="AWS CLI identity command" text="aws sts get-caller-identity --query Arn --output text" />
      </li>
      <li>
        <strong>Let it assume tenants’ roles.</strong> Give that identity <code>sts:AssumeRole</code> on the role each tenant creates, <code>QucelerateGateway</code>. Bedrock must also be enabled on the gateway (<code>BEDROCK_AWS_REGION</code>).
        <Commands label="IAM policy statement" text={'{\n  "Effect": "Allow",\n  "Action": "sts:AssumeRole",\n  "Resource": "arn:aws:iam::*:role/QucelerateGateway"\n}'} />
      </li>
      <li>
        <strong>Publish the CloudFormation template (optional).</strong> For tenants’ one-click “Launch in AWS” link, upload <code>aws-bedrock-role-v3.yaml</code> (from the QuCelerate pulumi repository) to an Amazon S3 bucket CloudFormation can read, and name its HTTPS URL. Without it, tenants get the AWS CLI and Terraform only.
        <Commands label="template upload command" text="aws s3 cp aws-bedrock-role-v3.yaml s3://example-bucket/aws-bedrock-role-v3.yaml" />
      </li>
      <li>
        <strong>Name them in the gateway’s settings.</strong>
        <Commands label="AWS settings" text={'GATEWAY_ONBOARDING_AWS_PRINCIPAL_ARN=arn:aws:iam::123456789012:role/example-gateway\nGATEWAY_ONBOARDING_AWS_TEMPLATE_URL=https://example-bucket.s3.amazonaws.com/aws-bedrock-role-v3.yaml'} />
      </li>
    </ol>
  );
}

function AzureSteps() {
  // The console is served by the gateway, so its address is the gateway's
  // public origin, which consent returns to (GATEWAY_ORIGIN).
  const origin = window.location.origin;
  const redirect = `${origin}/api/admin/v1/onboarding/azure/consent`;
  const create = [
    `APP_ID=$(az ad app create --display-name "QuCelerate gateway" --sign-in-audience AzureADMultipleOrgs --web-redirect-uris "${redirect}" --query appId --output tsv)`,
    'az ad sp create --id "$APP_ID"',
    'az ad app credential reset --id "$APP_ID" --display-name gateway --query password --output tsv',
    'az account show --query tenantId --output tsv',
  ].join('\n');
  return (
    <ol className="setup-steps">
      <li>
        <strong>Create the gateway’s multi-tenant Entra app</strong>, in the directory the gateway belongs to. Consent returns to <code>{redirect}</code>, which must be one of the app’s redirect URIs; it is this address, the gateway’s public origin. The third command prints the app’s client secret once, and the last the directory’s ID.
        <Commands label="Azure CLI commands" text={create} />
      </li>
      <li>
        <strong>Put the secret in the gateway’s secret store</strong>, never in a file kept with the code, and name the app in the gateway’s settings. The gateway signs in to each tenant’s directory as this app, so it needs a client secret (or workload identity), not a managed identity.
        <Commands label="Azure settings" text={`AZURE_TENANT_ID=<the directory ID>\nAZURE_CLIENT_ID=<APP_ID>\nAZURE_CLIENT_SECRET=<the client secret, from the secret store>\nGATEWAY_ONBOARDING_AZURE_CLIENT_ID=<APP_ID>\nGATEWAY_ORIGIN=${origin}`} />
      </li>
    </ol>
  );
}

function GoogleSteps() {
  const create = [
    'gcloud iam service-accounts create gateway --project example-project-123456 --display-name "QuCelerate gateway"',
    'gcloud services enable iamcredentials.googleapis.com --project example-project-123456',
  ].join('\n');
  return (
    <ol className="setup-steps">
      <li>
        <strong>Create the gateway’s service account</strong> in a project of yours. Tenants let it impersonate a service account in their own project (<code>roles/iam.serviceAccountTokenCreator</code>), through the IAM Service Account Credentials API.
        <Commands label="gcloud commands" text={create} />
      </li>
      <li>
        <strong>Let the gateway authenticate as it.</strong> On Google Cloud, attach it to the gateway’s runtime: the Cloud Run service or Compute Engine instance’s service account, or GKE Workload Identity. Elsewhere, point <code>GOOGLE_APPLICATION_CREDENTIALS</code> at a workload identity federation configuration that impersonates it (a file or URL credential source), or, last, a key file for it. Prefer anything to a key.
      </li>
      <li>
        <strong>Name it in the gateway’s settings.</strong>
        <Commands label="Google settings" text="GATEWAY_ONBOARDING_GOOGLE_SERVICE_ACCOUNT=gateway@example-project-123456.iam.gserviceaccount.com" />
      </li>
    </ol>
  );
}
