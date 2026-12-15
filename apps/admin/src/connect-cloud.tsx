import React, { useEffect, useRef, useState } from 'react';
import {
  allPages,
  api,
  newIdempotencyKey,
  type ApiProblem,
  type AwsInstructions,
  type AzureInstructions,
  type GoogleInstructions,
  type OnboardingSummary,
  type ProviderAccount,
  type ProviderCredential,
  type ProviderFamily,
  type ProviderSecretInput,
  type ReleasePage,
  type Verification,
  type VerifiedModel,
} from './api';
import {
  accountKeyOk,
  apiKeyCredential,
  apiKeyProblem,
  awsAccountId,
  awsCredential,
  awsRegion,
  azureAccountName,
  azureCredential,
  azureEndpoint,
  azureEndpointOk,
  azureFoundryEndpoint,
  consentReturn,
  defaultAccountKey,
  endpointName,
  googleCredential,
  googleLocation,
  googleProject,
  needsOperatorAllowance,
  openAiCompatibleCredential,
  openAiCompatibleEndpoint,
  splitAzureModels,
  uniqueAccountKey,
  uuid,
  type Cloud,
  type DirectAccount,
} from './connect-cloud-form';
import { AddProvider, type AddSource } from './add-provider';
import { Agreements } from './agreements-section';
import { onlyOnMantle } from './add-provider-form';
import { ActionError, ReportError, loadFailed, type SignIn } from './screen-feedback';
import { AppLink, Button, CheckOption, CopyButton, FormField, Select, TabPanel, Tabs, TextInput, buttonClass, Message } from './ui';
import { AccessNote } from './cloud-access-note';
import { CloudSetupGuide } from './cloud-setup-guide';

type Props = SignIn & { organizationId: string };
/** `deploymentAdmin`: the signed-in person administers the deployment, so a
 * cloud the gateway has no identity in shows the operator's steps. */
type ConnectProps = Props & { deploymentAdmin?: boolean };

const cloudLabels: Record<Cloud, string> = { anthropic: 'Anthropic', openai: 'OpenAI', aws: 'Amazon Web Services', azure: 'Microsoft Azure', google: 'Google Cloud', 'openai-compatible': 'OpenAI-compatible endpoint' };
const cloudModels: Record<Cloud, string> = {
  anthropic: 'Claude, with an API key from the Anthropic Console',
  openai: 'GPT models, with a project API key',
  aws: 'Amazon Bedrock',
  azure: 'Azure OpenAI and AI Foundry',
  google: 'Gemini on Agent Platform',
  'openai-compatible': 'vLLM, llama.cpp, Ollama or any other /v1 API',
};

/** The server's problem; a response without one keeps its HTTP status and
 * code; status 0 means no response, an unknown outcome. */
export function problemOf(caught: unknown, detail: string): ApiProblem {
  const failure = caught as { problem?: ApiProblem; status?: number; code?: string };
  if (failure.problem) return failure.problem;
  if (typeof failure.status === 'number' && failure.status > 0) {
    return { ...loadFailed(detail), status: failure.status, code: failure.code ?? 'request_failed' };
  }
  return loadFailed(detail);
}

/**
 * Connect a provider: the tenant creates, in its own cloud, what lets the
 * gateway reach its models without a key (instructions rendered for this
 * organization), or enters an Anthropic or OpenAI API key or an
 * OpenAI-compatible endpoint; then the gateway verifies the connection by
 * signing in as it will, and the credential is stored for a provider
 * account.
 */
export function ConnectCloud({ organizationId, deploymentAdmin = false, ...signIn }: ConnectProps) {
  const returned = useRef(consentReturn(window.location.search)).current;
  // A return for another organization waits, unread and in the address,
  // until that organization is selected (switching remounts this screen).
  const elsewhere = Boolean(returned?.organization && returned.organization !== organizationId);
  const consent = elsewhere ? null : returned;
  const [summary, setSummary] = useState<OnboardingSummary | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [cloud, setCloud] = useState<Cloud | null>(returned ? 'azure' : null);
  useEffect(() => {
    // The consent return is read once; the address bar is left clean.
    if (consent) window.history.replaceState(window.history.state, '', window.location.pathname);
  }, [consent]);
  useEffect(() => {
    let current = true;
    setProblem(null);
    api.onboarding(organizationId).then(
      value => { if (current) setSummary(value); },
      caught => { if (current) setProblem(problemOf(caught, 'Cloud onboarding could not be loaded.')); },
    );
    return () => { current = false; };
  }, [organizationId, attempt]);
  // API keys need no gateway cloud identity: Anthropic and OpenAI are
  // always offered, even while the onboarding summary loads or if it
  // fails. Once it loads, every cloud is listed; one the operator has named
  // no identity for opens what that takes instead of the wizard.
  const clouds = summary ? (['aws', 'azure', 'google'] as const) : [];
  const offered: Cloud[] = ['anthropic', 'openai', ...clouds, ...(summary?.openai_compatible !== undefined ? ['openai-compatible' as const] : [])];
  const unset = (item: Cloud) => Boolean(summary) && (item === 'aws' || item === 'azure' || item === 'google') && !summary?.[item];
  return (
    <div className="connect-cloud">
      <div className="section-header">
        <div>
          <h2>Connect a provider</h2>
          <p className="muted">Let the gateway call models in your own accounts. Connect an Anthropic or OpenAI account with an API key, or a cloud account without a long-lived key: you create a role or grant in your cloud. Or connect any endpoint that speaks the OpenAI API, such as a model server you run. The gateway checks the connection before anything is saved.</p>
        </div>
      </div>
      <div className="cloud-choices" role="radiogroup" aria-label="Provider">
        {offered.map(item => (
          <button key={item} type="button" role="radio" aria-checked={cloud === item} className={cloud === item ? 'cloud-choice active' : 'cloud-choice'} onClick={() => setCloud(item)}>
            <strong>{cloudLabels[item]}</strong>
            <span className="muted">{cloudModels[item]}</span>
            {unset(item) && <span className="cloud-choice-note">Needs setup by the gateway’s operator</span>}
          </button>
        ))}
      </div>
      {/* Where the cloud choices would be. */}
      {problem && <ReportError problem={problem} what="cloud onboarding" onRetry={() => setAttempt(value => value + 1)} {...signIn} />}
      {!problem && !summary && <Message kind="info">Loading cloud onboarding…</Message>}
      {(cloud === 'anthropic' || cloud === 'openai') && <ConnectDirect key={cloud} account={cloud} organizationId={organizationId} {...signIn} />}
      {cloud === 'aws' && summary?.aws && <ConnectAws organizationId={organizationId} {...signIn} />}
      {(cloud === 'aws' || cloud === 'azure' || cloud === 'google') && unset(cloud) && <CloudSetupGuide key={cloud} cloud={cloud} deploymentAdmin={deploymentAdmin} />}
      {elsewhere && (
        <Message kind="info">Microsoft returned consent for another of your organizations. Switch to it to continue connecting Azure there.</Message>
      )}
      {cloud === 'azure' && summary?.azure && (
        <ConnectAzure organizationId={organizationId} consent={consent} {...signIn} />
      )}
      {cloud === 'google' && summary?.google && <ConnectGoogle organizationId={organizationId} gateway={summary.google.service_account} {...signIn} />}
      {cloud === 'openai-compatible' && summary?.openai_compatible && (
        <ConnectOpenAiCompatible organizationId={organizationId} allowed={summary.openai_compatible.private_endpoints} {...signIn} />
      )}
    </div>
  );
}

function ConnectAws({ organizationId, ...signIn }: Props) {
  const [account, setAccount] = useState('');
  const [region, setRegion] = useState('us-east-1');
  const [acceptAgreements, setAcceptAgreements] = useState(false);
  const [batchBucket, setBatchBucket] = useState('');
  const [batchRole, setBatchRole] = useState('');
  const [errors, setErrors] = useState<Record<string, string>>({});
  // Instructions are kept with the inputs they were rendered for, and shown
  // only while those are still the form's.
  const [instructions, setInstructions] = useState<{ for: string; value: AwsInstructions } | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [loading, setLoading] = useState(false);
  const batch = batchBucket.trim() && batchRole.trim() ? { bucket: batchBucket.trim(), serviceRoleArn: batchRole.trim() } : undefined;
  const current = `${awsAccountId(account)}|${awsRegion(region)}|${acceptAgreements}|${batch?.bucket ?? ''}|${batch?.serviceRoleArn ?? ''}`;
  const show = async (event: React.FormEvent) => {
    event.preventDefault();
    const accountId = awsAccountId(account);
    const regionId = awsRegion(region);
    const next: Record<string, string> = {};
    if (!accountId) next.account = 'Enter the 12-digit account ID.';
    if (!regionId) next.region = 'Enter a region such as us-east-1.';
    if (!batch && batchBucket.trim()) next.batchRole = 'Enter the batch service role’s ARN, or clear the bucket.';
    if (!batch && batchRole.trim()) next.batchBucket = 'Enter the staging bucket, or clear the role.';
    setErrors(next);
    if (!accountId || !regionId || Object.keys(next).length) return;
    setProblem(null);
    setLoading(true);
    const requested = `${accountId}|${regionId}|${acceptAgreements}|${batch?.bucket ?? ''}|${batch?.serviceRoleArn ?? ''}`;
    try {
      setInstructions({ for: requested, value: await api.awsOnboarding(organizationId, accountId, regionId, acceptAgreements, batch) });
    } catch (caught) {
      setProblem(problemOf(caught, 'The instructions could not be loaded.'));
    } finally {
      setLoading(false);
    }
  };
  const accountId = awsAccountId(account);
  const shown = instructions?.for === current ? instructions.value : null;
  return (
    <>
      <Step number={1} title="Your AWS account">
        <form className="connect-form" onSubmit={show}>
          <FormField label="Account ID" htmlFor="aws-account" error={errors.account}>
            <TextInput id="aws-account" inputMode="numeric" placeholder="123456789012" value={account} onChange={event => setAccount(event.target.value)} />
          </FormField>
          <FormField label="Region" htmlFor="aws-region" hint="Where you use Bedrock." error={errors.region}>
            <TextInput id="aws-region" value={region} onChange={event => setRegion(event.target.value)} />
          </FormField>
          <CheckOption id="aws-accept-agreements" checked={acceptAgreements} onChange={event => setAcceptAgreements(event.target.checked)}>
            Also let the gateway accept model agreements{' '}
            <span className="muted">
              (an administrator’s choice under Availability; it creates AWS Marketplace subscriptions billed per use). With it on, a model’s first ordinary call can also
              create its subscription, as Bedrock subscribes on first use when the role may; the gateway never offers such a model by itself before its agreement is available.
            </span>
          </CheckOption>
          <details className="connect-more" open={Boolean(batchBucket || batchRole || errors.batchBucket || errors.batchRole)}>
            <summary>Batches (optional)</summary>
            <p className="muted">To run Bedrock batch inference jobs, name the S3 bucket batches are staged in and the service role Bedrock assumes to read and write it. The role can then create, read and stop batch jobs, pass that role to Bedrock, and use that bucket.</p>
            <FormField label="Staging bucket" htmlFor="aws-batch-bucket" error={errors.batchBucket}>
              <TextInput id="aws-batch-bucket" value={batchBucket} spellCheck={false} placeholder="my-gateway-batches" onChange={event => setBatchBucket(event.target.value)} />
            </FormField>
            <FormField label="Batch service role ARN" htmlFor="aws-batch-role" hint="Trusts bedrock.amazonaws.com and may read and write the bucket." error={errors.batchRole}>
              <TextInput id="aws-batch-role" value={batchRole} spellCheck={false} placeholder="arn:aws:iam::123456789012:role/BedrockBatch" onChange={event => setBatchRole(event.target.value)} />
            </FormField>
          </details>
          <div className="dialog-actions"><Button type="submit" loading={loading}>Show instructions</Button></div>
        </form>
        <ActionError problem={problem} action="see the instructions" {...signIn} />
      </Step>
      {shown && accountId && (
        <>
          <Step number={2} title="Create the role in your account">
            <p className="muted">
              The role <code>QucelerateGateway</code> lets only the gateway call Bedrock in your account, and only for this organization (external ID <code>{shown.external_id}</code>).{' '}
              {shown.accept_model_agreements
                ? 'It can invoke and list models, and accept a model’s AWS Marketplace agreement when an administrator asks for it. A model’s first ordinary call can then also create its subscription.'
                : 'It can invoke and list models, nothing else.'}
              {shown.batch_bucket && <> It can also run batch jobs staged in <code>{shown.batch_bucket}</code>.</>}
            </p>
            <p><AccessNote family="bedrock" /></p>
            {shown.launch_url
              ? <>
                  <Message kind="warning" className="connect-account-note" title={<>Sign in to AWS account {accountId} first</>}>
                    The link opens CloudFormation in whichever account your browser is signed in to. If AWS asks you to sign in, or shows another account, sign in to {accountId} and open the link again. Then review and create the stack.
                  </Message>
                  <p><a className={buttonClass()} href={shown.launch_url} target="_blank" rel="noopener noreferrer">Launch in AWS CloudFormation</a></p>
                </>
              : <p className="muted">One-click setup is not available in this region's partition: use the AWS CLI or Terraform.</p>}
            <Scripts scripts={[['AWS CLI', shown.cli, 'qucelerate-aws.sh'], ['Terraform', shown.terraform, 'qucelerate-aws.tf']]} />
            {shown.update_cli && (
              <details className="connect-more">
                <summary>Already have the stack?</summary>
                <p className="muted">
                  If CloudFormation says the stack <code>qucelerate-gateway</code> already exists (<code>AlreadyExistsException</code>), this account was set up before. Update the stack instead, to give the role the current permissions: open the stack in CloudFormation, choose <strong>Update stack</strong>, then <strong>Replace existing template</strong> with the Amazon S3 URL{shown.template_url && <> <code>{shown.template_url}</code></>}, and keep the parameters. Or run:
                </p>
                <Scripts scripts={[['AWS CLI update', shown.update_cli, 'qucelerate-aws-update.sh']]} />
              </details>
            )}
          </Step>
          <Finish
            {...signIn}
            organizationId={organizationId}
            number={3}
            family="bedrock"
            defaultKey={defaultAccountKey('aws', accountId)}
            credential={awsCredential(accountId, awsRegion(region) ?? region)}
            subject={`role ${shown.role_arn}`}
            companion={{
              family: 'bedrock-mantle',
              label: 'OpenAI-compatible endpoint',
              // The default keeps the name this endpoint's account was given
              // when it was connected on its own.
              keyFor: key => (key === defaultAccountKey('aws', accountId) ? `bedrock-mantle-${accountId}` : `${key}-mantle`),
              name: 'Bedrock’s OpenAI-compatible endpoint',
              serves: 'only Bedrock’s OpenAI-compatible endpoint serves',
              unreachableHelp: <>If the role was created before it could use that endpoint, update the stack (see <em>Already have the stack?</em> above), then verify again.</>,
            }}
          />
        </>
      )}
    </>
  );
}

/** What the Azure form held when the person left for Microsoft's consent
 * page, so the flow resumes where it was when Microsoft sends them back.
 * `family`: from before one connection served both families (D-060); read,
 * no longer written. */
const azureDraftKey = 'gateway-connect-azure';
type AzureDraft = { organization: string; family?: ProviderFamily; resource: string; endpoint: string | null; batch?: boolean };

function saveAzureDraft(draft: AzureDraft) {
  try { sessionStorage.setItem(azureDraftKey, JSON.stringify(draft)); } catch { /* storage unavailable: the form starts empty on return */ }
}

function takeAzureDraft(organization: string): AzureDraft | null {
  try {
    const raw = sessionStorage.getItem(azureDraftKey);
    if (!raw) return null;
    const draft = JSON.parse(raw) as AzureDraft;
    if (draft.organization !== organization) return null;
    sessionStorage.removeItem(azureDraftKey);
    if (typeof draft.resource !== 'string') return null;
    if (draft.family !== undefined && draft.family !== 'azure-openai' && draft.family !== 'azure-ai-foundry') return null;
    // A Foundry draft's edited endpoint was the Foundry one; the field now
    // holds the Azure OpenAI one, which follows from the resource.
    return draft.family === 'azure-ai-foundry' ? { ...draft, endpoint: null } : draft;
  } catch {
    return null;
  }
}

/** Partner models on an Azure resource: those of a Foundry resource
 * (`AIServices`) that are not OpenAI's (D-060). */
const azureFoundryCompanion = (credential: ProviderSecretInput): Companion => ({
  family: 'azure-ai-foundry',
  label: 'Azure AI Foundry',
  keyFor: key => `${key}-foundry`,
  credential,
  // A classic Azure OpenAI resource serves only OpenAI's models.
  applies: main => main.resource_kind !== 'OpenAI',
  split: splitAzureModels,
  name: 'Azure AI Foundry on this resource',
  serves: 'of other providers (Claude, Grok, Mistral, …) that this Foundry resource serves',
  unreachableHelp: <>Other providers’ models need <strong>Cognitive Services User</strong> on a Foundry resource: run the instructions above again (they grant the role the resource’s kind needs), then verify again.</>,
});

function ConnectAzure({ organizationId, consent, ...signIn }: Props & { consent: ReturnType<typeof consentReturn> }) {
  // Back from consent: the form as it was left.
  const draft = useRef(consent ? takeAzureDraft(organizationId) : null).current;
  const [resource, setResource] = useState(draft?.resource ?? '');
  // The Azure OpenAI endpoint; Foundry's follows from it.
  const [endpoint, setEndpoint] = useState(draft?.endpoint ?? '');
  const [endpointEdited, setEndpointEdited] = useState(Boolean(draft?.endpoint));
  const [tenant, setTenant] = useState(consent?.tenant ?? '');
  // Batches use OpenAI-format deployments, which either kind of resource
  // serves.
  const [batch, setBatch] = useState(draft?.batch === true);
  const [errors, setErrors] = useState<Record<string, string>>({});
  // Instructions are kept with the resource they were rendered for, and
  // shown only while it is still the form's.
  const [instructions, setInstructions] = useState<{ for: string; value: AzureInstructions } | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [loading, setLoading] = useState(false);
  const accountName = azureAccountName(resource);
  useEffect(() => {
    if (accountName && !endpointEdited) setEndpoint(azureEndpoint(accountName, 'azure-openai'));
  }, [accountName, endpointEdited]);
  const load = async (forResource: string, forBatch: boolean) => {
    setProblem(null);
    setLoading(true);
    try {
      // No family: the scripts grant the role the resource's kind needs.
      setInstructions({ for: `${forResource}|${forBatch}`, value: await api.azureOnboarding(organizationId, forResource, forBatch) });
    } catch (caught) {
      setProblem(problemOf(caught, 'The instructions could not be loaded.'));
    } finally {
      setLoading(false);
    }
  };
  useEffect(() => {
    // Resumed after consent: show where the person was.
    if (draft && azureAccountName(draft.resource)) void load(draft.resource.trim(), draft.batch === true);
    // Once, on return.
  }, []);
  const show = (event: React.FormEvent) => {
    event.preventDefault();
    if (!accountName) {
      setErrors({ resource: 'Paste the resource ID from the resource’s JSON view or Properties page.' });
      return;
    }
    setErrors({});
    void load(resource.trim(), batch);
  };
  const tenantId = uuid(tenant);
  const endpointOk = azureEndpointOk(endpoint, 'azure-openai');
  const endpointError = endpoint && !endpointOk ? 'Use the resource’s openai.azure.com or cognitiveservices.azure.com address.' : undefined;
  const foundryEndpoint = endpointOk ? azureFoundryEndpoint(endpoint) : null;
  const shown = instructions?.for === `${resource.trim()}|${batch}` ? instructions.value : null;
  return (
    <>
      {consent?.error && <Message kind="error">Consent was not granted ({consent.error}). An administrator of your Entra directory must approve the gateway.</Message>}
      {consent?.tenant && <Message kind="success">Consent granted for directory {consent.tenant}.</Message>}
      <Step number={1} title="Your Azure resource">
        <form className="connect-form" onSubmit={show}>
          <FormField label="Resource ID" htmlFor="azure-resource" hint="Your Azure OpenAI or Foundry resource, from its JSON view or Properties page. The gateway reads its kind and offers every model it serves." error={errors.resource}>
            <TextInput id="azure-resource" value={resource} spellCheck={false} placeholder="/subscriptions/…/providers/Microsoft.CognitiveServices/accounts/…" onChange={event => setResource(event.target.value)} />
          </FormField>
          {/* The endpoint follows from the resource; changing it is the exception. */}
          <details className="connect-more" open={Boolean(endpointError) || endpointEdited}>
            <summary>Endpoint{endpoint && !endpointEdited ? `: ${endpoint}` : ''}</summary>
            <FormField
              label="Endpoint"
              htmlFor="azure-endpoint"
              hint={`The resource’s Azure OpenAI endpoint, which requests to OpenAI’s models call. Change it only for a custom domain. On a Foundry resource, other providers’ models are called at ${foundryEndpoint ?? 'the matching services.ai.azure.com address'}, which follows from it.`}
              error={endpointError}
            >
              <TextInput id="azure-endpoint" value={endpoint} spellCheck={false} placeholder="https://<resource>.openai.azure.com" onChange={event => { setEndpointEdited(true); setEndpoint(event.target.value); }} />
            </FormField>
          </details>
          <CheckOption id="azure-batch" checked={batch} onChange={event => setBatch(event.target.checked)}>
            Also let the gateway run batches{' '}
            <span className="muted">(creates a custom role that may upload batch files and create and cancel batch jobs; batches run on OpenAI’s models and also need a deployment of a batch type).</span>
          </CheckOption>
          <div className="dialog-actions"><Button type="submit" loading={loading}>Show instructions</Button></div>
        </form>
        <ActionError problem={problem} action="see the instructions" {...signIn} />
      </Step>
      {shown && accountName && (
        <>
          <Step number={2} title="Approve the gateway and give it access">
            <p className="muted">
              First, an administrator of your Microsoft Entra directory approves the gateway’s app (client ID <code>{shown.client_id}</code>). Microsoft sends you back here.
            </p>
            <p>
              <a className={buttonClass()} href={shown.consent_url} onClick={() => saveAzureDraft({ organization: organizationId, resource: resource.trim(), endpoint: endpointEdited ? endpoint : null, batch })}>Grant consent in Microsoft Entra</a>
            </p>
            <FormField label="Directory (tenant) ID" htmlFor="azure-tenant" hint="Filled in after consent, or from Microsoft Entra ID → Overview." error={tenant && !tenantId ? 'Enter the directory ID, a UUID.' : undefined}>
              <TextInput id="azure-tenant" value={tenant} onChange={event => setTenant(event.target.value)} placeholder="00000000-0000-0000-0000-000000000000" />
            </FormField>
            {shown.roles_by_kind
              ? <p className="muted">Then grant the gateway’s app the role your resource’s kind needs: <strong>{shown.roles_by_kind.OpenAI}</strong> on an Azure OpenAI resource, <strong>{shown.roles_by_kind.AIServices}</strong> on a Foundry resource, whose other providers’ models need it. The scripts read the kind and grant the right one, and <strong>Reader</strong>{shown.batch ? ', and the batch role they create' : ''}.</p>
              : <p className="muted">Then grant the gateway’s app <strong>{shown.role}</strong> on the resource{shown.batch ? ', and the batch role the scripts create' : ''}.</p>}
            <Scripts scripts={[['Azure CLI', shown.cli, 'qucelerate-azure.sh'], ['Terraform', shown.terraform, 'qucelerate-azure.tf']]} />
            <p><AccessNote family="azure-ai-foundry" /></p>
          </Step>
          {tenantId && endpointOk && foundryEndpoint && (
            <Finish
              {...signIn}
              organizationId={organizationId}
              number={3}
              family="azure-openai"
              defaultKey={defaultAccountKey('azure', accountName)}
              credential={azureCredential(tenantId, endpoint, resource)}
              subject={`directory ${tenantId}`}
              companion={azureFoundryCompanion(azureCredential(tenantId, foundryEndpoint, resource))}
            />
          )}
        </>
      )}
    </>
  );
}

function ConnectGoogle({ organizationId, gateway, ...signIn }: Props & { gateway: string }) {
  const [project, setProject] = useState('');
  const [location, setLocation] = useState('global');
  const [batchBucket, setBatchBucket] = useState('');
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [instructions, setInstructions] = useState<{ for: string; value: GoogleInstructions } | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [loading, setLoading] = useState(false);
  const show = async (event: React.FormEvent) => {
    event.preventDefault();
    const projectId = googleProject(project);
    const next: Record<string, string> = {};
    if (!projectId) next.project = 'Enter the project ID (lowercase, as in the console’s project picker).';
    if (!googleLocation(location)) next.location = 'Enter global, or a region such as us-central1.';
    setErrors(next);
    if (!projectId || Object.keys(next).length) return;
    setProblem(null);
    setLoading(true);
    try {
      setInstructions({ for: `${projectId}|${batchBucket.trim()}`, value: await api.googleOnboarding(organizationId, projectId, batchBucket.trim() || undefined) });
    } catch (caught) {
      setProblem(problemOf(caught, 'The instructions could not be loaded.'));
    } finally {
      setLoading(false);
    }
  };
  const projectId = googleProject(project);
  const locationId = googleLocation(location);
  const shown = projectId && instructions?.for === `${projectId}|${batchBucket.trim()}` ? instructions.value : null;
  return (
    <>
      <Step number={1} title="Your Google Cloud project">
        <form className="connect-form" onSubmit={show}>
          <FormField label="Project ID" htmlFor="google-project" error={errors.project}>
            <TextInput id="google-project" value={project} placeholder="my-project-123" onChange={event => setProject(event.target.value)} />
          </FormField>
          <FormField label="Location" htmlFor="google-location" hint="global, or a region such as us-central1." error={errors.location}>
            <TextInput id="google-location" value={location} onChange={event => setLocation(event.target.value)} />
          </FormField>
          <details className="connect-more" open={Boolean(batchBucket)}>
            <summary>Batches (optional)</summary>
            <FormField label="Staging bucket" htmlFor="google-batch-bucket" hint="The Cloud Storage bucket batch prediction jobs are staged in. The service account and Agent Platform’s service agent can then read and write it.">
              <TextInput id="google-batch-bucket" value={batchBucket} spellCheck={false} placeholder="my-gateway-batches" onChange={event => setBatchBucket(event.target.value)} />
            </FormField>
          </details>
          <div className="dialog-actions"><Button type="submit" loading={loading}>Show instructions</Button></div>
        </form>
        <ActionError problem={problem} action="see the instructions" {...signIn} />
      </Step>
      {shown && projectId && locationId && (
        <>
          <Step number={2} title="Create the service account and let the gateway use it">
            <p className="muted">
              Creates <code>{shown.service_account}</code> with access to Agent Platform, and lets the gateway (<code>{gateway}</code>) act as it. No key is created.
              {shown.batch_bucket && <> It and Agent Platform’s service agent can also read and write <code>{shown.batch_bucket}</code> for batches.</>}
            </p>
            <p><a className={buttonClass()} href={shown.cloud_shell_url} target="_blank" rel="noopener noreferrer">Open Cloud Shell</a> <span className="muted">Then paste the gcloud script.</span></p>
            <Scripts scripts={[['gcloud', shown.gcloud, 'qucelerate-google.sh'], ['Terraform', shown.terraform, 'qucelerate-google.tf']]} />
            <p><AccessNote family="gemini" /></p>
          </Step>
          <Finish
            {...signIn}
            organizationId={organizationId}
            number={3}
            family="gemini"
            defaultKey={defaultAccountKey('google', projectId)}
            credential={googleCredential(projectId, locationId)}
            subject={`service account ${shown.service_account}`}
          />
        </>
      )}
    </>
  );
}

function ConnectOpenAiCompatible({ organizationId, allowed, ...signIn }: Props & { allowed: string[] }) {
  const [url, setUrl] = useState('');
  const [apiKey, setApiKey] = useState('');
  const endpoint = openAiCompatibleEndpoint(url);
  return (
    <>
      <Step number={1} title="Your endpoint">
        <p className="muted">The base URL that request paths such as <code>chat/completions</code> and <code>models</code> follow, usually ending in <code>/v1</code>.</p>
        <div className="connect-form">
          <FormField label="Base URL" htmlFor="compatible-endpoint" error={url.trim() && !endpoint ? 'Enter an http or https URL with no user name, query or fragment, such as https://models.example.com/v1.' : undefined}>
            <TextInput id="compatible-endpoint" value={url} placeholder="https://models.example.com/v1" list={allowed.length ? 'compatible-allowed' : undefined} onChange={event => setUrl(event.target.value)} />
          </FormField>
          {allowed.length > 0 && (
            <datalist id="compatible-allowed">
              {allowed.map(origin => <option key={origin} value={`${origin}/v1`} />)}
            </datalist>
          )}
          <FormField label="API key" htmlFor="compatible-key" hint="Leave empty if the endpoint takes none. Sent as a bearer token, and stored encrypted.">
            <TextInput id="compatible-key" type="password" autoComplete="off" value={apiKey} onChange={event => setApiKey(event.target.value)} />
          </FormField>
        </div>
        {endpoint && needsOperatorAllowance(endpoint, allowed) && (
          <Message kind="info">
            The gateway reaches endpoints over HTTPS at public addresses. One on a private network or over plain HTTP works only if this gateway’s operator allows its origin
            {allowed.length ? <>; allowed now: {allowed.map((origin, index) => <React.Fragment key={origin}>{index ? ', ' : ' '}<code>{origin}</code></React.Fragment>)}.</> : '.'}
          </Message>
        )}
      </Step>
      {endpoint && (
        <Finish
          {...signIn}
          organizationId={organizationId}
          number={2}
          family="openai-compatible"
          defaultKey={defaultAccountKey('openai-compatible', endpointName(endpoint))}
          credential={openAiCompatibleCredential(endpoint, apiKey)}
          subject={`endpoint ${new URL(endpoint).host}`}
        />
      )}
    </>
  );
}

const directAccounts: Record<DirectAccount, { name: string; console: string; where: string; placeholder: string }> = {
  anthropic: { name: 'Anthropic', console: 'https://console.anthropic.com/settings/keys', where: 'the Anthropic Console, under API keys', placeholder: 'sk-ant-api03-…' },
  openai: { name: 'OpenAI', console: 'https://platform.openai.com/api-keys', where: 'the OpenAI platform, under API keys, for the project to bill', placeholder: 'sk-proj-…' },
};

/** An Anthropic or OpenAI account, reached with an API key. */
function ConnectDirect({ account, organizationId, ...signIn }: Props & { account: DirectAccount }) {
  const [apiKey, setApiKey] = useState('');
  const [touched, setTouched] = useState(false);
  const about = directAccounts[account];
  const problem = apiKeyProblem(account, apiKey);
  return (
    <>
      <Step number={1} title={`Your ${about.name} API key`}>
        <p className="muted">
          Create a key in <a href={about.console} target="_blank" rel="noopener noreferrer">{about.where}</a>. The gateway calls {about.name} with it for every request routed to this account, and {about.name} bills your account.
        </p>
        <div className="connect-form">
          <FormField
            label="API key"
            htmlFor={`${account}-key`}
            hint="Stored encrypted, and never shown again. A key used only by the gateway, with a spend limit set in your account, is recommended."
            error={touched || apiKey ? (problem ?? undefined) : undefined}
          >
            <TextInput id={`${account}-key`} type="password" autoComplete="off" spellCheck={false} required aria-required="true" placeholder={about.placeholder} value={apiKey} onBlur={() => setTouched(true)} onChange={event => setApiKey(event.target.value)} />
          </FormField>
        </div>
      </Step>
      {!problem && (
        <Finish
          {...signIn}
          organizationId={organizationId}
          number={2}
          family={account}
          defaultKey={defaultAccountKey(account, 'main')}
          uniqueDefault
          credential={apiKeyCredential(apiKey)}
          subject={`${about.name} account with this key`}
        />
      )}
    </>
  );
}

function Step({ number, title, children }: { number: number; title: string; children: React.ReactNode }) {
  return (
    <section className="connect-step" aria-labelledby={`connect-step-${number}`}>
      <h3 id={`connect-step-${number}`}><span className="step-number" aria-hidden="true">{number}</span>{title}</h3>
      {children}
    </section>
  );
}

/** Copyable, downloadable scripts, one shown at a time. */
export function Scripts({ scripts }: { scripts: [string, string, string][] }) {
  const [shown, setShown] = useState(0);
  const [label, text, filename] = scripts[shown];
  const download = () => {
    const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    link.click();
    URL.revokeObjectURL(url);
  };
  return (
    <div className="scripts">
      <Tabs id={`setup-${filename.replace(/[^a-z0-9]+/gi, '-')}`} label="Setup method" tabs={scripts.map(([name], index) => [String(index), name] as const)} value={String(shown)} onChange={next => setShown(Number(next))} />
      <TabPanel id={`setup-${filename.replace(/[^a-z0-9]+/gi, '-')}`} value={String(shown)}>
        <pre className="script" aria-label={label}><code>{text}</code></pre>
      </TabPanel>
      <div className="row-actions">
        <CopyButton text={text} label={`Copy the ${label} script`} />
        <Button variant="ghost" type="button" onClick={download}>Download {filename}</Button>
      </div>
    </div>
  );
}

/** Another endpoint the same sign-in reaches, checked and added with the
 * main one as one connection, under its own provider account (`keyFor` the
 * account the main one is named): Bedrock's OpenAI-compatible endpoint
 * (D-055), or a Foundry resource's partner models (D-060). */
type Companion = {
  family: ProviderFamily;
  label: string;
  keyFor: (key: string) => string;
  /** Its own credential, when it is not the main one's (Azure: another
   * endpoint of the same resource and directory). */
  credential?: ProviderSecretInput;
  /** Checked only after the main check connects, and only if this says the
   * main check found it applies; without it, both are checked together. */
  applies?: (main: Verification) => boolean;
  /** The models each account offers. By default the companion's only
   * where the main one does not serve them (D-055). */
  split?: (main: VerifiedModel[], companion: VerifiedModel[]) => [VerifiedModel[], VerifiedModel[]];
  /** What it is called in prose: "Bedrock’s OpenAI-compatible endpoint". */
  name: string;
  /** What it serves: "only Bedrock’s OpenAI-compatible endpoint serves". */
  serves: string;
  /** Why it may be unreachable, and what to do. */
  unreachableHelp: React.ReactNode;
};

/** Verify the connection, then store it for a provider account the catalog declares. */
function Finish({ organizationId, number, family, defaultKey: named, uniqueDefault = false, credential, subject, title = 'Check the connection', intro, companion, ...signIn }: SignIn & {
  organizationId: string;
  number: number;
  /** Another endpoint checked and added with this one as one connection:
   * its models join the same list. */
  companion?: Companion;
  /** The step's heading, and a note before its standard explanation. */
  title?: string;
  intro?: React.ReactNode;
  family: ProviderFamily;
  defaultKey: string;
  /** The default name says nothing about the account (an API key's
   * `anthropic-main`), so a name already taken is not this account: suggest
   * a free one. A cloud's default names its account, which the existing
   * account of that name is. */
  uniqueDefault?: boolean;
  credential: ProviderSecretInput;
  subject: string;
}) {
  // Every account name in the catalog when the form opened: an account
  // added here later does not move the suggestion off it.
  const [taken, setTaken] = useState<ReadonlySet<string> | null>(null);
  const defaultKey = uniqueDefault && taken ? uniqueAccountKey(named, taken) : named;
  const [key, setKey] = useState(defaultKey);
  const [keyEdited, setKeyEdited] = useState(false);
  const [verification, setVerification] = useState<Verification | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [verifying, setVerifying] = useState(false);
  const [accounts, setAccounts] = useState<ProviderAccount[] | null>(null);
  const [companionAccounts, setCompanionAccounts] = useState<ProviderAccount[]>([]);
  // What checking the companion endpoint found; null until checked, or
  // when the check itself failed.
  const [companionVerification, setCompanionVerification] = useState<Verification | null>(null);
  // The main check found the companion does not apply (a classic Azure
  // OpenAI resource): nothing to check or warn about.
  const [companionSkipped, setCompanionSkipped] = useState(false);
  // Bumped when Add provider activates a release declaring the account.
  const [reload, setReload] = useState(0);
  const [added, setAdded] = useState<{ summary: string; accounts: ProviderAccount[]; models: Record<string, string[]> } | null>(null);
  const companionKey = companion?.keyFor(key) ?? null;
  const companionCredential = companion?.credential ?? credential;
  const body = JSON.stringify([key, family, credential, companionCredential]);
  // What the form holds now, read when a check answers: a result is shown
  // only for the values it checked, never for values edited meanwhile.
  const latest = useRef(body);
  latest.current = body;
  // A changed credential or account is a new check.
  const checked = useRef<string | null>(null);
  useEffect(() => {
    if (!keyEdited) setKey(defaultKey);
  }, [defaultKey, keyEdited]);
  useEffect(() => {
    if (checked.current !== body) {
      setVerification(null);
      setCompanionVerification(null);
      setCompanionSkipped(false);
      setAdded(null);
    }
  }, [body]);
  useEffect(() => {
    let current = true;
    allPages<ProviderAccount, ReleasePage<ProviderAccount>>(token => api.listProviderAccounts(organizationId, { page_size: 100, page_token: token })).then(
      ({ items }) => {
        if (!current) return;
        setTaken(before => before ?? new Set(items.map(account => account.adapter_instance_key)));
        setAccounts(items.filter(account => account.family === family));
        setCompanionAccounts(companion ? items.filter(account => account.family === companion.family) : []);
      },
      () => { if (current) { setTaken(before => before ?? new Set()); setAccounts([]); setCompanionAccounts([]); } },
    );
    return () => { current = false; };
  }, [organizationId, family, companion?.family, reload]); // eslint-disable-line react-hooks/exhaustive-deps
  const verify = async () => {
    const requested = body;
    setProblem(null);
    setVerifying(true);
    try {
      checked.current = requested;
      // The companion's failure leaves its models out rather than failing
      // the connection. It is checked alongside, or, when the main check
      // decides whether it applies, after it.
      const checkCompanion = () => (companion && companionKey
        ? api.verifyCredential(organizationId, companionKey, companion.family, companionCredential).catch(() => null)
        : Promise.resolve(null));
      let result: Verification;
      let extra: Verification | null = null;
      let skipped = false;
      if (companion?.applies) {
        result = await api.verifyCredential(organizationId, key, family, credential);
        skipped = result.status !== 'connected' || !companion.applies(result);
        if (!skipped) extra = await checkCompanion();
      } else {
        [result, extra] = await Promise.all([api.verifyCredential(organizationId, key, family, credential), checkCompanion()]);
      }
      if (latest.current === requested) {
        setVerification(result);
        setCompanionVerification(extra);
        setCompanionSkipped(skipped);
      }
    } catch (caught) {
      checked.current = null;
      if (latest.current === requested) setProblem(problemOf(caught, 'The connection could not be checked.'));
    } finally {
      setVerifying(false);
    }
  };
  // The account just added counts as declared even if reading the catalog
  // again fails, so its connection can still be saved.
  const declaredAs = (name: string | null, listed: ProviderAccount[] | null) => (name === null
    ? null
    : listed?.find(account => account.adapter_instance_key === name)
      ?? added?.accounts.find(account => account.adapter_instance_key === name)
      ?? null);
  const declared = declaredAs(key, accounts);
  const companionConnected = verification?.status === 'connected' && companionVerification?.status === 'connected';
  const companionDeclared = companionConnected ? declaredAs(companionKey, companionAccounts) : null;
  // Each account's share of the models: by default, the companion's that
  // the main endpoint does not also serve.
  // Without the companion's list, the main one's share still applies.
  const split = companion?.split ?? ((main: VerifiedModel[], other: VerifiedModel[]) => [main, onlyOnMantle(other, main)]);
  const [mainModels, companionModels] = split(verification?.models ?? [], companionConnected ? companionVerification.models ?? [] : []);
  const toAdd: AddSource[] = [
    ...(verification && !declared ? [{ accountKey: key, family, verification: verification.models ? { ...verification, models: mainModels } : verification }] : []),
    ...(companion && companionKey && companionConnected && !companionDeclared && companionModels.length > 0
      ? [{ accountKey: companionKey, family: companion.family, verification: { ...companionVerification, models: companionModels }, label: companion.label }]
      : []),
  ];
  const toSave = [declared, companionDeclared].filter((account): account is ProviderAccount => account !== null);
  const credentialFor = (name: string) => (name === companionKey ? companionCredential : credential);
  return (
    <Step number={number} title={title}>
      {intro}
      <p className="muted">The gateway signs in to your {subject} exactly as it will for requests, and lists what it can call. Nothing is saved or billed.</p>
      <FormField label="Provider account name" htmlFor="connect-key" hint="How the catalog refers to this connection." error={key && !accountKeyOk(key) ? 'Lowercase letters, digits, dots, dashes and underscores.' : undefined}>
        {accounts && accounts.length > 0
          ? (
            <Select id="connect-key" value={declared ? key : ''} onChange={event => { setKeyEdited(true); setKey(event.target.value || defaultKey); }}>
              <option value="">New: {defaultKey}</option>
              {accounts.map(account => <option key={account.id} value={account.adapter_instance_key}>{account.adapter_instance_key}</option>)}
            </Select>
          )
          : <TextInput id="connect-key" value={key} onChange={event => { setKeyEdited(true); setKey(event.target.value.trim()); }} />}
      </FormField>
      <div className="dialog-actions"><Button onClick={() => void verify()} loading={verifying} disabled={!accountKeyOk(key) || (uniqueDefault && !taken)}>Verify connection</Button></div>
      <ActionError problem={problem} action="verify cloud connections" {...signIn} />
      {verification && <VerificationResult verification={verification} />}
      {verification?.status === 'connected' && companion && !companionSkipped && (
        companionConnected
          ? companionModels.length > 0 && <p className="muted">Also {companionModels.length === 1 ? 'one model' : `${companionModels.length} models`} {companion.serves}, listed with the others; they are added as <code>{companionKey}</code>.</p>
          : <Message kind="warning" title={`${companion.name} is not reachable`}>
              {companionVerification?.message ?? 'It could not be checked.'} Its models are left out. {companion.unreachableHelp}
            </Message>
      )}
      {added && <Message kind="success">{added.summary}</Message>}
      {verification?.status === 'connected' && toSave.length > 0 && (
        <SaveCredential key={toSave.map(account => account.adapter_instance_key).join(' ')} {...signIn} organizationId={organizationId} accounts={toSave} credentialFor={credentialFor} added={added?.models ?? {}} />
      )}
      {verification?.status === 'connected' && toAdd.length > 0 && (
        <AddProvider key={toAdd.map(source => source.accountKey).join(' ')} {...signIn} organizationId={organizationId} sources={toAdd} onAdded={(summary, accounts, models) => { setAdded(before => ({ summary, accounts: [...(before?.accounts ?? []), ...accounts], models: { ...before?.models, ...models } })); setReload(count => count + 1); }} />
      )}
    </Step>
  );
}

/** How often the connect flow looks at the account's first check. */
const CHECK_POLL_MS = 3_000;
/** How long it waits for that check before showing the agreements anyway. */
const CHECK_WAIT_MS = 120_000;

/** Accept the AWS Marketplace agreements the models just added need: once
 * the account's first check has recorded which do (agreements are known
 * from that evidence), the chosen ones are listed, ready to accept. */
function AgreementsAfterCheck({ organizationId, account, job, models, ...signIn }: SignIn & {
  organizationId: string;
  account: ProviderAccount;
  /** The check saving started; null when it could not start, undefined
   * until it answers. */
  job: string | null | undefined;
  models: string[];
}) {
  const [ready, setReady] = useState(false);
  // Why the check recorded nothing, if it did not finish: the panel then
  // says so instead of that no model needs an agreement.
  const [unfinished, setUnfinished] = useState<string | undefined>(undefined);
  useEffect(() => {
    if (job === undefined) return undefined;
    const give = (reason?: string) => { setUnfinished(reason); setReady(true); };
    if (job === null) { give('The account’s first check could not be started.'); return undefined; }
    let current = true;
    const started = Date.now();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = () => {
      api.getSyncJob(organizationId, job).then(
        found => {
          if (!current) return;
          if (found.status === 'queued' || found.status === 'running') {
            if (Date.now() - started < CHECK_WAIT_MS) { timer = setTimeout(poll, CHECK_POLL_MS); return; }
            give('The account’s first check has not finished.');
            return;
          }
          give(found.status === 'succeeded' ? undefined : 'The account’s first check failed.');
        },
        () => { if (current) give('The account’s first check could not be followed.'); },
      );
    };
    poll();
    return () => { current = false; if (timer) clearTimeout(timer); };
  }, [organizationId, job]);
  return (
    <section className="connect-agreements" aria-label={`Model agreements for ${account.adapter_instance_key}`}>
      <h4>Accept model agreements</h4>
      <p className="muted">
        Bedrock refuses calls to a model sold through AWS Marketplace (Anthropic’s, and other sellers’) until the account accepts its agreement. The models you just added that need one are chosen below: review each offer’s rates and terms, then accept them.
      </p>
      {ready
        ? <Agreements {...signIn} organizationId={organizationId} account={account} canChange only={models} unfinished={unfinished} />
        : <Message kind="info">The gateway is checking which of the models you added need an agreement…</Message>}
    </section>
  );
}

export function VerificationResult({ verification }: { verification: Verification }) {
  const kind = verification.status === 'connected' ? 'success' : verification.status === 'failed' ? 'error' : '';
  const models = verification.models ?? [];
  return (
    <Message kind={kind || 'info'} role="status" aria-live="polite">
      <p><strong>{verification.status === 'connected' ? 'Connected.' : verification.status === 'awaiting_approval' ? 'Awaiting the operator’s approval.' : verification.status === 'not_configured' ? 'Not available on this gateway.' : 'Not connected.'}</strong> {verification.message}</p>
      {verification.region && <p className="muted">Region: {verification.region}</p>}
      {models.length > 0 && (
        <details>
          <summary>{verification.model_count ?? models.length} available</summary>
          <ul className="model-list">
            {models.slice(0, 50).map(model => <li key={model.model}><code>{model.model}</code>{model.display_name && model.display_name !== model.model ? ` · ${model.display_name}` : ''}</li>)}
          </ul>
          {models.length > 50 && <p className="muted">and {models.length - 50} more</p>}
        </details>
      )}
    </Message>
  );
}

function SaveCredential({ organizationId, accounts, credentialFor, added, ...signIn }: SignIn & {
  organizationId: string;
  /** One connection's accounts, saved together. */
  accounts: ProviderAccount[];
  /** Each account's credential: the same sign-in, at its own endpoint. */
  credentialFor: (name: string) => ProviderSecretInput;
  /** The models just added, per account: once saved, those that need an
   * AWS Marketplace agreement are offered to accept. */
  added: Record<string, string[]>;
}) {
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [submitting, setSubmitting] = useState(false);
  // Per account: the request in flight, and whether it is saved, so a
  // retry after a failure saves only what is left.
  const attempts = useRef(new Map<string, { key: string; version: number | null }>());
  const done = useRef(new Set<string>());
  const [saved, setSaved] = useState(false);
  const [checking, setChecking] = useState(false);
  // The check each saved account started, which agreements wait for.
  const [jobs, setJobs] = useState<Record<string, string | null>>({});
  const names = accounts.map(account => account.adapter_instance_key);
  const save = async () => {
    setProblem(null);
    setSubmitting(true);
    try {
      for (const account of accounts) {
        const name = account.adapter_instance_key;
        if (done.current.has(name)) continue;
        let attempt = attempts.current.get(name);
        if (!attempt) {
          // Replacing a stored credential is guarded by its version.
          const stored = await allPages<ProviderCredential, { items: ProviderCredential[]; next_page_token?: string | null }>(token => api.listCredentials(organizationId, { page_size: 100, page_token: token }));
          const current = stored.items.find(item => item.adapter_instance_key === name) ?? null;
          attempt = { key: newIdempotencyKey(), version: current?.version ?? null };
          attempts.current.set(name, attempt);
        }
        try {
          await api.setCredential(organizationId, name, credentialFor(name), attempt.version, attempt.key);
        } catch (caught) {
          // The server answered: the next save is a new request, against
          // the version then stored. Only an unknown outcome keeps its key,
          // so a retry replays a save whose response was lost.
          if (problemOf(caught, '').status !== 0) attempts.current.delete(name);
          throw caught;
        }
        done.current.add(name);
        // Check what the account offers now that it can be reached;
        // Discovery and Availability show the result. Best effort: Check
        // now there starts one too.
        api.startSyncJob(organizationId, name, newIdempotencyKey()).then(
          started => { setChecking(true); setJobs(before => ({ ...before, [name]: started.data.id })); },
          () => setJobs(before => ({ ...before, [name]: null })),
        );
      }
      setSaved(true);
    } catch (caught) {
      setProblem(problemOf(caught, 'The connection could not be saved.'));
    } finally {
      setSubmitting(false);
    }
  };
  const list = (items: string[]) => items.map((name, index) => <React.Fragment key={name}>{index > 0 && ' and '}<strong>{name}</strong></React.Fragment>);
  if (saved) {
    return (
      <>
        <Message kind="success">Saved for {list(names)}. Requests to {names.length === 1 ? 'its' : 'their'} models now use this connection.</Message>
        {accounts
          .filter(account => account.family === 'bedrock' && (added[account.adapter_instance_key]?.length ?? 0) > 0)
          .map(account => (
            <AgreementsAfterCheck
              key={account.adapter_instance_key}
              {...signIn}
              organizationId={organizationId}
              account={account}
              job={jobs[account.adapter_instance_key]}
              models={added[account.adapter_instance_key]}
            />
          ))}
        <div className="next-steps">
          <h4>Next</h4>
          <ol>
            <li><AppLink to="/admin/policies/budgets">Add a budget</AppLink>: every request is charged against one, and with none every request is refused.</li>
            <li><AppLink to="/admin/identities">Create an API key</AppLink> for the application that calls the model.</li>
            <li>{checking ? `The gateway is checking what ${names.length === 1 ? 'this account offers' : 'these accounts offer'}; ` : ''}<AppLink to="/admin/models/availability">Availability</AppLink> shows which models it can call.</li>
          </ol>
        </div>
      </>
    );
  }
  return (
    <>
      <div className="dialog-actions"><Button onClick={() => void save()} loading={submitting}>Save for {names.join(' and ')}</Button></div>
      {problem?.code === 'version_conflict'
        ? <Message kind="error">Someone changed {names.length === 1 ? 'this account’s' : 'an account’s'} credential meanwhile. Save again to replace the current one with this connection.</Message>
        : <ActionError problem={problem} action="save provider credentials" {...signIn} />}
    </>
  );
}
