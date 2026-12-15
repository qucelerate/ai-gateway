import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { ConnectCloud } from './connect-cloud';

const ORG = '64bd1ec5-dbcc-4bbc-b0f4-9dcf3e1581f2';
const TENANT = '00000000-0000-4000-8000-000000000010';
const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
const summary = {
  aws: { principal_arn: 'arn:aws:iam::123456789012:user/example-gateway', external_id: `qucelerate-${ORG}`, role_name: 'QucelerateGateway' },
  azure: { client_id: '00000000-0000-4000-8000-000000000020' },
  google: { service_account: 'gateway-dev@gw.iam.gserviceaccount.com' },
};
let verified: unknown;
const connected = { status: 'connected', message: 'The gateway signed in and can see 2 models.', model_count: 2, models: [{ model: 'anthropic.claude', display_name: null }, { model: 'us.amazon.nova-micro-v1:0', display_name: 'Nova Micro' }], region: 'us-east-2' };

const baseManifest = {
  release: { version: 'v1' },
  providers: [{ adapter_instance_key: 'openai-main', family: 'openai' }],
  deployments: [{ name: 'gpt', model: 'gpt-4o', location: null, adapter_instance_key: 'openai-main', capabilities: [{ operation: 'chat', max_input_bytes: 4096, max_output_tokens: 32, max_tokens_per_byte: 1, tokenizer: 'configured', reservation_ttl_seconds: 17, chat_input_count_mode: 'unsupported' }] }],
  prices: [{ deployment: 'gpt', operation: 'chat', input_minor_per_token: 250, output_minor_per_token: 1000, cached_input_minor_per_token: 125, reasoning_minor_per_token: 0, other_minor_per_token: 0, currency: 'USD', source: 'test', source_version: 'v1', confidence: 'known' }],
  routes: [{ alias: 'smart', operation: 'chat', deployment: 'gpt' }],
};

describe('connect a cloud', () => {
  let container: HTMLDivElement;
  let root: Root;
  let fetchMock: ReturnType<typeof vi.fn>;
  let accounts: unknown[];
  let activation: () => Response | Promise<Response>;
  let accountsFail: boolean;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    accounts = [];
    activation = () => json({ release: { id: 'rel-2' }, activation_version: 4 });
    accountsFail = false;
    verified = connected;
    fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/onboarding')) return json(summary);
      if (url.includes('/onboarding/aws?')) {
        const accept = url.includes('accept_agreements=true');
        return json({ role_arn: 'arn:aws:iam::123456789012:role/QucelerateGateway', external_id: `qucelerate-${ORG}`, launch_url: 'https://us-east-2.console.aws.amazon.com/cloudformation/home?region=us-east-2#/stacks/quickcreate?templateURL=x', template_url: 'x', update_cli: 'aws cloudformation update-stack --stack-name qucelerate-gateway', accept_model_agreements: accept, actions: accept ? ['bedrock:InvokeModel', 'aws-marketplace:Subscribe'] : ['bedrock:InvokeModel'], cli: accept ? 'aws iam create-role ... aws-marketplace:Subscribe' : 'aws iam create-role ...', terraform: 'resource "aws_iam_role" "x" {}' });
      }
      if (url.includes('/onboarding/azure')) {
        const consent = { consent_url: `https://login.microsoftonline.com/organizations/v2.0/adminconsent?state=${ORG}`, client_id: summary.azure.client_id, batch: url.includes('batch=true'), terraform: 'resource "azurerm_role_assignment" "x" {}' };
        if (!url.includes('family=')) {
          return json({ ...consent, role: 'Cognitive Services OpenAI User or Cognitive Services User, by the resource\'s kind', roles_by_kind: { OpenAI: 'Cognitive Services OpenAI User', AIServices: 'Cognitive Services User' }, cli: 'kind=$(az cognitiveservices account show --query kind -o tsv)\naz role assignment create --role "$role"' });
        }
        const role = url.includes('family=azure-ai-foundry') ? 'Cognitive Services User' : 'Cognitive Services OpenAI User';
        return json({ ...consent, role, cli: `az role assignment create --role "${role}"` });
      }
      if (url.includes('/onboarding/google?')) {
        return json({ service_account: 'qucelerate-gateway@acme-ai-123.iam.gserviceaccount.com', project_id: 'acme-ai-123', gcloud: 'gcloud iam service-accounts create ...', cloud_shell_url: 'https://shell.cloud.google.com/?cloudshell_project=acme-ai-123', terraform: 'resource "google_service_account" "x" {}' });
      }
      if (url.includes('/onboarding/verify')) return json(verified);
      if (url.endsWith('/catalog/releases/rel-1/manifest')) return json(baseManifest);
      if (url.endsWith('/activate')) return activation();
      if (url.endsWith('/catalog/releases') && init?.method === 'POST') {
        const manifest = JSON.parse(String(init.body));
        return json({ id: 'rel-2', version: manifest.release.version, digest: 'd', created_at: '', sealed_at: '', active: false, activated_at: null }, 201);
      }
      if (url.includes('/catalog/releases?')) return json({ items: [{ id: 'rel-1', version: 'v1', digest: 'd', created_at: '', sealed_at: '', active: true, activated_at: '' }], next_page_token: null, activation_version: 3 });
      if (url.includes('/price-observations?')) return json({ items: [{ source: 'aws-price-list:bedrock', snapshot_id: 's', item: 'Claude 3 Haiku', model: null, region: 'us-east-2', currency: 'USD', per_tokens: 1000, input: '0.00025', output: '0.00125', cached_input: null, reasoning: null, other: null }], next_page_token: null });
      if (url.includes('/provider-accounts') && accountsFail) return json({}, 500);
      if (url.includes('/provider-accounts')) return json({ release_id: 'r', items: accounts, next_page_token: null });
      if (url.includes('/catalog/credentials') && init?.method === 'PUT') return json({ adapter_instance_key: 'bedrock-main', family: 'bedrock', key_id: '0123456789abcdef', version: 1, created_at: '', rotated_at: '' }, 201);
      if (url.includes('/catalog/credentials')) return json({ items: [], next_page_token: null });
      return json({}, 404);
    });
    vi.stubGlobal('fetch', fetchMock);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
    window.history.replaceState(null, '', '/');
  });

  const settle = async () => {
    for (let i = 0; i < 8; i += 1) await act(async () => { await Promise.resolve(); });
  };
  const render = async () => {
    act(() => root.render(<ConnectCloud organizationId={ORG} />));
    await settle();
  };
  const button = (text: string) => Array.from(container.querySelectorAll('button')).find(node => node.textContent?.startsWith(text)) as HTMLButtonElement;
  const setInput = (id: string, value: string) => {
    const input = document.getElementById(id) as HTMLInputElement;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    return input;
  };
  const submit = async (input: HTMLElement) => {
    act(() => ((input as HTMLInputElement).form as HTMLFormElement).requestSubmit());
    await settle();
  };
  const verifyBodies = () => fetchMock.mock.calls
    .filter(([url]) => String(url).includes('/onboarding/verify'))
    .map(([, init]) => JSON.parse(String((init as RequestInit).body)));

  const choices = () => Array.from(container.querySelectorAll('.cloud-choice')).map(node => node.querySelector('strong')?.textContent);
  const renderAs = async (deploymentAdmin: boolean) => {
    act(() => root.render(<ConnectCloud organizationId={ORG} deploymentAdmin={deploymentAdmin} />));
    await settle();
  };
  const guide = () => container.querySelector('.cloud-setup-guide')?.textContent ?? '';

  it('lists every cloud, marking the ones the gateway has no identity in', async () => {
    fetchMock.mockImplementation(async () => json({ aws: null, azure: null, google: summary.google }));
    await render();
    expect(choices()).toEqual(['Anthropic', 'OpenAI', 'Amazon Web Services', 'Microsoft Azure', 'Google Cloud']);
    expect(button('Amazon Web Services').textContent).toContain('Needs setup by the gateway’s operator');
    expect(button('Microsoft Azure').textContent).toContain('Needs setup by the gateway’s operator');
    expect(button('Google Cloud').textContent).not.toContain('Needs setup');
    // A configured cloud opens its wizard, unchanged.
    act(() => button('Google Cloud').click());
    expect(container.querySelector('.cloud-setup-guide')).toBeNull();
    expect(document.getElementById('google-project')).not.toBeNull();
  });

  it('always offers Anthropic and OpenAI, which need no cloud identity', async () => {
    fetchMock.mockImplementation(async () => json({ aws: null, azure: null, google: null }));
    await render();
    expect(choices()).toEqual(['Anthropic', 'OpenAI', 'Amazon Web Services', 'Microsoft Azure', 'Google Cloud']);
    expect(container.querySelector('h2')?.textContent).toBe('Connect a provider');
    expect(container.textContent).not.toContain('No cloud onboarding');
    expect(container.textContent).not.toContain('GATEWAY_ONBOARDING');
  });

  it('tells a tenant admin the operator enables an unconfigured cloud first, without settings', async () => {
    fetchMock.mockImplementation(async () => json({ aws: null, azure: null, google: null }));
    await renderAs(false);
    for (const cloud of ['Amazon Web Services', 'Microsoft Azure', 'Google Cloud']) {
      act(() => button(cloud).click());
      expect(guide()).toContain('The gateway’s operator has to enable this first');
      expect(guide()).not.toMatch(/GATEWAY_|AZURE_|GOOGLE_|BEDROCK_/);
      expect(container.querySelector('.cloud-setup-guide pre')).toBeNull();
    }
    expect(guide()).toContain('Google Cloud is not set up on this gateway yet');
    // No wizard: nothing is asked of the gateway for it.
    expect(document.getElementById('google-project')).toBeNull();
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('/onboarding/'))).toBe(false);
  });

  it('shows a deployment admin the operator’s AWS steps', async () => {
    fetchMock.mockImplementation(async () => json({ aws: null, azure: summary.azure, google: summary.google }));
    await renderAs(true);
    act(() => button('Amazon Web Services').click());
    expect(guide()).toContain('AWS is not set up on this gateway yet');
    expect(guide()).not.toContain('has to enable this first');
    expect(guide()).toContain('aws sts get-caller-identity');
    expect(guide()).toContain('"Action": "sts:AssumeRole"');
    expect(guide()).toContain('aws-bedrock-role-v3.yaml');
    expect(guide()).toContain('GATEWAY_ONBOARDING_AWS_PRINCIPAL_ARN=arn:aws:iam::123456789012:role/example-gateway');
    expect(guide()).toContain('GATEWAY_ONBOARDING_AWS_TEMPLATE_URL=');
    expect(guide()).toContain('restart or redeploy the gateway');
    expect(document.getElementById('aws-account')).toBeNull();
    // Configured clouds still open their wizard.
    act(() => button('Microsoft Azure').click());
    expect(container.querySelector('.cloud-setup-guide')).toBeNull();
  });

  it('shows a deployment admin the Azure app commands, with this gateway’s consent redirect', async () => {
    fetchMock.mockImplementation(async () => json({ aws: summary.aws, azure: null, google: summary.google }));
    await renderAs(true);
    act(() => button('Microsoft Azure').click());
    const redirect = `${window.location.origin}/api/admin/v1/onboarding/azure/consent`;
    const commands = container.querySelector('pre[aria-label="Azure CLI commands"]')?.textContent ?? '';
    expect(commands).toContain('az ad app create');
    expect(commands).toContain('--sign-in-audience AzureADMultipleOrgs');
    expect(commands).toContain(`--web-redirect-uris "${redirect}"`);
    expect(commands).toContain('az ad app credential reset');
    const settings = container.querySelector('pre[aria-label="Azure settings"]')?.textContent ?? '';
    expect(settings).toContain('AZURE_CLIENT_SECRET=');
    expect(settings).toContain('GATEWAY_ONBOARDING_AZURE_CLIENT_ID=');
    expect(settings).toContain(`GATEWAY_ORIGIN=${window.location.origin}`);
    expect(guide()).toContain('secret store');
  });

  it('shows a deployment admin the Google service account and how the gateway signs in as it', async () => {
    fetchMock.mockImplementation(async () => json({ aws: summary.aws, azure: summary.azure, google: null }));
    await renderAs(true);
    act(() => button('Google Cloud').click());
    expect(guide()).toContain('gcloud iam service-accounts create gateway');
    expect(guide()).toContain('GOOGLE_APPLICATION_CREDENTIALS');
    expect(guide()).toContain('Workload Identity');
    expect(guide()).toContain('GATEWAY_ONBOARDING_GOOGLE_SERVICE_ACCOUNT=gateway@example-project-123456.iam.gserviceaccount.com');
    expect(document.getElementById('google-project')).toBeNull();
  });

  it('connects an OpenAI-compatible endpoint, with the operator\'s private origins offered', async () => {
    const origin = 'http://qwen38-27b-lb.qwen38-27b.svc.cluster.local:8080';
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/onboarding')) return json({ aws: null, azure: null, google: null, openai_compatible: { private_endpoints: [origin] } });
      if (url.includes('/onboarding/verify')) return json({ status: 'connected', message: 'The gateway signed in and can see 1 models.', model_count: 1, models: [{ model: 'qwen3.8-27b', display_name: null }], region: null });
      if (url.includes('/provider-accounts')) return json({ release_id: 'r', items: [], next_page_token: null });
      return json({}, init?.method ? 500 : 404);
    });
    await render();
    expect(Array.from(container.querySelectorAll('.cloud-choice')).map(node => node.querySelector('strong')?.textContent)).toEqual(['Anthropic', 'OpenAI', 'Amazon Web Services', 'Microsoft Azure', 'Google Cloud', 'OpenAI-compatible endpoint']);
    act(() => button('OpenAI-compatible endpoint').click());
    expect(Array.from(container.querySelectorAll('#compatible-allowed option')).map(node => node.getAttribute('value'))).toEqual([`${origin}/v1`]);
    // Not a URL: no check is offered.
    setInput('compatible-endpoint', 'models/v1');
    expect(container.textContent).toContain('Enter an http or https URL');
    expect(button('Verify connection')).toBeUndefined();
    // Private and not allowed: the check is offered, with the operator's part explained.
    setInput('compatible-endpoint', 'http://10.0.0.5:8080/v1');
    expect(container.textContent).toContain('only if this gateway’s operator allows its origin');
    // An allowed origin needs no explanation.
    setInput('compatible-endpoint', `${origin}/v1/`);
    expect(container.textContent).not.toContain('only if this gateway’s operator allows its origin');
    setInput('compatible-key', 'sk-local');
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[0]).toEqual({
      adapter_instance_key: 'openai-compatible-qwen38-27b-lb',
      family: 'openai-compatible',
      credential: { endpoint: `${origin}/v1`, api_key: 'sk-local' },
    });
    expect(container.textContent).toContain('Connected.');
    expect(container.textContent).toContain('Add it as a provider');
    // Without a key, none is sent.
    setInput('compatible-key', '');
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[1].credential).toEqual({ endpoint: `${origin}/v1` });
  });

  it('connects an AWS account: instructions, verification, then the catalog', async () => {
    await render();
    act(() => button('Amazon Web Services').click());
    setInput('aws-account', '1234-5678-9012');
    await submit(setInput('aws-region', 'us-east-2'));
    expect(fetchMock.mock.calls.map(([url]) => String(url))).toContain(`/api/admin/v1/organizations/${ORG}/onboarding/aws?account_id=123456789012&region=us-east-2`);
    const launch = Array.from(container.querySelectorAll('a')).find(node => node.textContent === 'Launch in AWS CloudFormation');
    expect(launch?.getAttribute('href')).toContain('quickcreate');
    // The account to sign in to is a warning read before the link, not after.
    const note = container.querySelector('.connect-account-note');
    expect(note?.textContent).toContain('Sign in to AWS account 123456789012 first');
    expect(note && launch && note.compareDocumentPosition(launch) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(container.querySelector('pre.script')?.textContent).toContain('aws iam create-role');
    act(() => button('Terraform').click());
    expect(container.querySelector('pre.script')?.textContent).toContain('aws_iam_role');
    // An account whose stack exists is told how to update it.
    const existing = Array.from(container.querySelectorAll('details')).find(node => node.querySelector('summary')?.textContent === 'Already have the stack?');
    expect(existing?.textContent).toContain('AlreadyExistsException');
    expect(existing?.querySelector('pre.script')?.textContent).toContain('aws cloudformation update-stack');

    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[0]).toEqual({
      adapter_instance_key: 'bedrock-123456789012',
      family: 'bedrock',
      credential: { role_arn: 'arn:aws:iam::123456789012:role/QucelerateGateway' },
    });
    expect(container.textContent).toContain('Connected.');
    expect(container.textContent).toContain('Region: us-east-2');
    // Not declared by the catalog yet: it is offered to add, not saved.
    expect(container.textContent).toContain('Add it as a provider');
    expect(button('Save for')).toBeUndefined();
  });

  it('lets the role accept model agreements only when asked', async () => {
    await render();
    act(() => button('Amazon Web Services').click());
    setInput('aws-account', '123456789012');
    const box = document.getElementById('aws-accept-agreements') as HTMLInputElement;
    expect(box.checked).toBe(false);
    await submit(setInput('aws-region', 'us-east-2'));
    expect(container.textContent).toContain('It can invoke and list models, nothing else.');
    expect(container.textContent).toContain('need access AWS grants on request');
    act(() => box.click());
    await submit(box);
    const urls = fetchMock.mock.calls.map(([url]) => String(url)).filter(url => url.includes('/onboarding/aws?'));
    expect(urls[0]).not.toContain('accept_agreements');
    expect(urls[1]).toContain('accept_agreements=true');
    expect(container.textContent).toContain('accept a model’s AWS Marketplace agreement when an administrator asks');
    expect(container.textContent).toContain('first ordinary call can then also create its subscription');
    expect(container.querySelector('pre.script')?.textContent).toContain('aws-marketplace:Subscribe');
  });

  it('adds the optional batch sections only when they are filled in', async () => {
    await render();
    act(() => button('Amazon Web Services').click());
    setInput('aws-account', '123456789012');
    setInput('aws-region', 'us-east-2');
    // A bucket without a role is asked to be completed, not sent.
    await submit(setInput('aws-batch-bucket', 'acme-batches'));
    expect(container.textContent).toContain('Enter the batch service role’s ARN, or clear the bucket.');
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('/onboarding/aws?'))).toBe(false);
    await submit(setInput('aws-batch-role', 'arn:aws:iam::123456789012:role/BedrockBatch'));
    const aws = fetchMock.mock.calls.map(([url]) => String(url)).filter(url => url.includes('/onboarding/aws?'));
    expect(aws).toEqual([`/api/admin/v1/organizations/${ORG}/onboarding/aws?account_id=123456789012&region=us-east-2&batch_bucket=acme-batches&batch_role_arn=arn%3Aaws%3Aiam%3A%3A123456789012%3Arole%2FBedrockBatch`]);

    act(() => button('Microsoft Azure').click());
    await settle();
    const resource = '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme';
    setInput('azure-resource', resource);
    const box = document.getElementById('azure-batch') as HTMLInputElement;
    expect(box.checked).toBe(false);
    act(() => box.click());
    await submit(box);
    const azure = fetchMock.mock.calls.map(([url]) => String(url)).filter(url => url.includes('/onboarding/azure?')).pop();
    // Batches run on OpenAI's models, which either kind of resource serves.
    expect(azure).toContain('batch=true');
    expect(azure).not.toContain('family=');
    expect(container.textContent).toContain('and the batch role they create');

    act(() => button('Google Cloud').click());
    setInput('google-project', 'acme-ai-123');
    await submit(setInput('google-batch-bucket', 'acme-batches'));
    expect(fetchMock.mock.calls.map(([url]) => String(url)).filter(url => url.includes('/onboarding/google?')).pop()).toBe(`/api/admin/v1/organizations/${ORG}/onboarding/google?project_id=acme-ai-123&batch_bucket=acme-batches`);
  });

  it('saves a verified connection for a provider account the catalog declares', async () => {
    accounts = [{ id: 'a', release_id: 'r', adapter_instance_key: 'bedrock-main', family: 'bedrock', deployment_count: 2 }];
    await render();
    act(() => button('Amazon Web Services').click());
    await submit(setInput('aws-account', '123456789012'));
    const select = document.getElementById('connect-key') as HTMLSelectElement;
    act(() => {
      select.value = 'bedrock-main';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[0].adapter_instance_key).toBe('bedrock-main');
    act(() => button('Save for bedrock-main').click());
    await settle();
    const [[url, init]] = fetchMock.mock.calls.filter(([, request]) => (request as RequestInit | undefined)?.method === 'PUT');
    expect(url).toBe(`/api/admin/v1/organizations/${ORG}/catalog/credentials/bedrock-main`);
    expect(JSON.parse(String((init as RequestInit).body))).toEqual({ role_arn: 'arn:aws:iam::123456789012:role/QucelerateGateway' });
    expect(new Headers((init as RequestInit).headers).get('If-Match')).toBe('*');
    expect(container.textContent).toContain('Saved for bedrock-main');
    // It checks what the account offers, and says what is left to do.
    const started = fetchMock.mock.calls.find(([address, request]) => String(address).endsWith('/catalog/sync-jobs') && (request as RequestInit | undefined)?.method === 'POST');
    expect(JSON.parse(String((started![1] as RequestInit).body))).toEqual({ adapter_instance_key: 'bedrock-main' });
    const links = Array.from(container.querySelectorAll('.next-steps a')).map(node => node.getAttribute('href'));
    expect(links).toEqual(['/admin/policies/budgets', '/admin/identities', '/admin/models/availability']);
  });

  it('continues Azure after consent with the directory filled in, then verifies its resource', async () => {
    window.history.replaceState(null, '', `/admin/providers?connect=azure&organization=${ORG}&tenant=${TENANT}`);
    await render();
    // The consent return is consumed and the address cleaned.
    expect(window.location.search).toBe('');
    expect(container.textContent).toContain(`Consent granted for directory ${TENANT}`);
    await submit(setInput('azure-resource', '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme'));
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('/onboarding/azure?resource_id=%2Fsubscriptions'))).toBe(true);
    expect((document.getElementById('azure-tenant') as HTMLInputElement).value).toBe(TENANT);
    const consent = Array.from(container.querySelectorAll('a')).find(node => node.textContent === 'Grant consent in Microsoft Entra');
    expect(consent?.getAttribute('href')).toContain('adminconsent');
    expect((document.getElementById('azure-endpoint') as HTMLInputElement).value).toBe('https://acme.openai.azure.com');
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[0]).toEqual({
      adapter_instance_key: 'azure-acme',
      family: 'azure-openai',
      // The resource ID too, so discovery can list its deployments.
      credential: { tenant_id: TENANT, endpoint: 'https://acme.openai.azure.com', resource_id: '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme' },
    });
  });

  it('shows Azure one step at a time, as AWS and Google', async () => {
    await render();
    act(() => button('Microsoft Azure').click());
    await settle();
    // Only the resource, until its instructions are asked for.
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('/onboarding/azure'))).toBe(false);
    expect(document.getElementById('azure-tenant')).toBeNull();
    expect(container.textContent).not.toContain('Grant consent in Microsoft Entra');
    // The endpoint follows the resource, behind a disclosure.
    const resource = '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme';
    setInput('azure-resource', resource);
    const more = container.querySelector('details.connect-more') as HTMLDetailsElement;
    expect(more.open).toBe(false);
    expect(more.querySelector('summary')?.textContent).toBe('Endpoint: https://acme.openai.azure.com');
    await submit(document.getElementById('azure-resource') as HTMLInputElement);
    expect(container.textContent).toContain('Approve the gateway and give it access');
    expect(container.querySelector('pre.script')?.textContent).toContain('az role assignment create');
    // No check until the directory is known.
    expect(container.textContent).not.toContain('Check the connection');
    setInput('azure-tenant', TENANT);
    expect(container.textContent).toContain('Check the connection');
    // A different resource hides what was shown for the last one.
    setInput('azure-resource', resource.replace('Acme', 'Other'));
    expect(container.textContent).not.toContain('Approve the gateway and give it access');
  });

  it('resumes Azure where it was left when Microsoft sends the person back', async () => {
    const resource = '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme';
    await render();
    act(() => button('Microsoft Azure').click());
    await settle();
    // One resource, no service to choose.
    expect(document.getElementById('azure-family')).toBeNull();
    await submit(setInput('azure-resource', resource));
    const consent = Array.from(container.querySelectorAll('a')).find(node => node.textContent === 'Grant consent in Microsoft Entra')!;
    // Leaving for Microsoft (the navigation itself is not followed here).
    consent.addEventListener('click', event => event.preventDefault());
    act(() => consent.click());
    expect(JSON.parse(sessionStorage.getItem('gateway-connect-azure')!)).toEqual({ organization: ORG, resource, endpoint: null, batch: false });
    act(() => root.unmount());
    root = createRoot(container);
    window.history.replaceState(null, '', `/admin/providers?connect=azure&organization=${ORG}&tenant=${TENANT}`);
    await render();
    expect((document.getElementById('azure-resource') as HTMLInputElement).value).toBe(resource);
    expect((document.getElementById('azure-tenant') as HTMLInputElement).value).toBe(TENANT);
    expect(container.textContent).toContain('Check the connection');
    // Taken once: a later visit starts empty.
    expect(sessionStorage.getItem('gateway-connect-azure')).toBeNull();
  });

  it('resumes a draft saved with a service from before one connection served both', async () => {
    const resource = '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme';
    sessionStorage.setItem('gateway-connect-azure', JSON.stringify({ organization: ORG, family: 'azure-ai-foundry', resource, endpoint: 'https://acme.services.ai.azure.com' }));
    window.history.replaceState(null, '', `/admin/providers?connect=azure&organization=${ORG}&tenant=${TENANT}`);
    await render();
    expect((document.getElementById('azure-resource') as HTMLInputElement).value).toBe(resource);
    // The Foundry endpoint it kept gives way to the resource's own.
    expect((document.getElementById('azure-endpoint') as HTMLInputElement).value).toBe('https://acme.openai.azure.com');
    expect(fetchMock.mock.calls.map(([url]) => String(url)).filter(url => url.includes('/onboarding/azure?')).pop()).not.toContain('family=');
    expect(container.textContent).toContain('Check the connection');
  });

  it('reports refused consent', async () => {
    window.history.replaceState(null, '', '/admin/providers?connect=azure&error=access_denied');
    await render();
    expect(container.textContent).toContain('Consent was not granted (access_denied)');
  });

  it('connects a Google project and explains an awaiting approval', async () => {
    const listing = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) =>
      String(url).includes('/onboarding/verify')
        ? json({ status: 'awaiting_approval', message: 'The gateway’s operator must approve this Google service account for your organization before the gateway signs in to it. Nothing was contacted.' })
        : listing(url, init));
    await render();
    act(() => button('Google Cloud').click());
    await submit(setInput('google-project', 'acme-ai-123'));
    expect(container.textContent).toContain('lets the gateway (gateway-dev@gw.iam.gserviceaccount.com) act as it');
    expect(Array.from(container.querySelectorAll('a')).find(node => node.textContent === 'Open Cloud Shell')?.getAttribute('href')).toContain('cloudshell_project=acme-ai-123');
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[0]).toEqual({
      adapter_instance_key: 'gemini-acme-ai-123',
      family: 'gemini',
      credential: { service_account: 'qucelerate-gateway@acme-ai-123.iam.gserviceaccount.com', project_id: 'acme-ai-123', location: 'global' },
    });
    expect(container.textContent).toContain('Awaiting the operator’s approval.');
  });

  it('asks for the resource only, and grants the role its kind needs', async () => {
    await render();
    act(() => button('Microsoft Azure').click());
    await settle();
    expect(document.getElementById('azure-family')).toBeNull();
    await submit(setInput('azure-resource', '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme'));
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('family='))).toBe(false);
    expect(container.querySelector('pre.script')?.textContent).toContain('az cognitiveservices account show');
    expect(container.textContent).toContain('Cognitive Services OpenAI User on an Azure OpenAI resource, Cognitive Services User on a Foundry resource');
    // The endpoint is the Azure OpenAI one; Foundry's follows from it.
    expect((document.getElementById('azure-endpoint') as HTMLInputElement).value).toBe('https://acme.openai.azure.com');
    expect(container.textContent).toContain('other providers’ models are called at https://acme.services.ai.azure.com');
  });

  it('keeps consent for another organization until it is selected', async () => {
    const other = '11111111-1111-1111-1111-111111111111';
    window.history.replaceState(null, '', `/admin/providers?connect=azure&organization=${other}&tenant=${TENANT}`);
    await render();
    expect(container.textContent).toContain('Microsoft returned consent for another of your organizations');
    // Not consumed: still in the address, and not applied here.
    expect(window.location.search).toContain(`organization=${other}`);
    expect(container.textContent).not.toContain('Consent granted');
  });

  it('ignores a check that answers after the values changed', async () => {
    let answer: (response: Response) => void = () => undefined;
    const listing = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation((url: string, init?: RequestInit) =>
      String(url).includes('/onboarding/verify') ? new Promise<Response>(resolve => { answer = resolve; }) : listing(url, init));
    await render();
    act(() => button('Amazon Web Services').click());
    await submit(setInput('aws-account', '123456789012'));
    act(() => button('Verify connection').click());
    await settle();
    // Edited while the check is in flight.
    setInput('connect-key', 'bedrock-other');
    answer(json(connected));
    await settle();
    expect(container.textContent).not.toContain('Connected.');
  });

  it('ignores instructions that answer after the account changed', async () => {
    let answer: (response: Response) => void = () => undefined;
    const listing = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation((url: string, init?: RequestInit) =>
      String(url).includes('/onboarding/aws?') ? new Promise<Response>(resolve => { answer = resolve; }) : listing(url, init));
    await render();
    act(() => button('Amazon Web Services').click());
    await submit(setInput('aws-account', '123456789012'));
    setInput('aws-account', '210987654321');
    answer(json({ role_arn: 'arn:aws:iam::123456789012:role/QucelerateGateway', external_id: 'x', launch_url: null, template_url: null, cli: 'old account', terraform: '' }));
    await settle();
    expect(container.querySelector('pre.script')).toBeNull();
    expect(container.textContent).not.toContain('old account');
  });

  it('saves again against the current version after a conflict', async () => {
    accounts = [{ id: 'a', release_id: 'r', adapter_instance_key: 'bedrock-main', family: 'bedrock', deployment_count: 2 }];
    let version = 3;
    const listing = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/catalog/credentials') && init?.method === 'PUT') {
        if (version === 3) {
          version = 4;
          return json({ type: '', code: 'version_conflict', title: '', status: 409, detail: '', instance: '', request_id: '' }, 409);
        }
        return json({ adapter_instance_key: 'bedrock-main', family: 'bedrock', key_id: '0123456789abcdef', version: 5, created_at: '', rotated_at: '' });
      }
      if (String(url).includes('/catalog/credentials')) {
        return json({ items: [{ adapter_instance_key: 'bedrock-main', family: 'bedrock', key_id: '0123456789abcdef', version, created_at: '', rotated_at: '' }], next_page_token: null });
      }
      return listing(url, init);
    });
    await render();
    act(() => button('Amazon Web Services').click());
    await submit(setInput('aws-account', '123456789012'));
    const select = document.getElementById('connect-key') as HTMLSelectElement;
    act(() => {
      select.value = 'bedrock-main';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    act(() => button('Verify connection').click());
    await settle();
    act(() => button('Save for bedrock-main').click());
    await settle();
    expect(container.textContent).toContain('Someone changed this account’s credential meanwhile.');
    act(() => button('Save for bedrock-main').click());
    await settle();
    const puts = fetchMock.mock.calls
      .filter(([, request]) => (request as RequestInit | undefined)?.method === 'PUT')
      .map(([, request]) => new Headers((request as RequestInit).headers));
    expect(puts.map(headers => headers.get('If-Match'))).toEqual(['"v3"', '"v4"']);
    expect(puts[1].get('Idempotency-Key')).not.toBe(puts[0].get('Idempotency-Key'));
    expect(container.textContent).toContain('Saved for bedrock-main');
  });

  it('checks the Google location before asking for instructions', async () => {
    await render();
    act(() => button('Google Cloud').click());
    setInput('google-project', 'acme-ai-123');
    await submit(setInput('google-location', 'US Central'));
    expect(container.textContent).toContain('Enter global, or a region such as us-central1.');
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('/onboarding/google?'))).toBe(false);
  });

  it('asks for the Azure commands again after a failure', async () => {
    let fail = true;
    const listing = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/onboarding/azure?resource_id=') && fail) {
        return json({ type: '', code: 'service_unavailable', title: '', status: 503, detail: 'down', instance: '', request_id: '' }, 503);
      }
      return listing(url, init);
    });
    await render();
    act(() => button('Microsoft Azure').click());
    await settle();
    const resource = '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme';
    const input = setInput('azure-resource', resource);
    await submit(input);
    const asked = () => fetchMock.mock.calls.filter(([url]) => String(url).includes('/onboarding/azure?resource_id=')).length;
    expect(asked()).toBe(1);
    fail = false;
    await submit(input);
    expect(asked()).toBe(2);
    expect(container.querySelector('pre.script')?.textContent).toContain('az role assignment create');
  });

  const requests = (method: string, path: RegExp) => fetchMock.mock.calls
    .filter(([url, init]) => path.test(String(url)) && ((init as RequestInit | undefined)?.method ?? 'GET') === method);
  const verifyAws = async () => {
    await render();
    act(() => button('Amazon Web Services').click());
    await submit(setInput('aws-account', '123456789012'));
    act(() => button('Verify connection').click());
    await settle();
  };
  const choose = (model: string) => {
    const box = Array.from(container.querySelectorAll('.check-option')).find(node => node.querySelector('code')?.textContent === model)?.querySelector('input') as HTMLInputElement;
    act(() => box.click());
  };

  it('adds a verified account to the catalog with the models, prices and aliases chosen', async () => {
    await verifyAws();
    expect(button('Add bedrock-123456789012 and activate').disabled).toBe(true);
    choose('anthropic.claude');
    setInput('add-anthropic-claude-alias', 'haiku');
    // The published price fills the form, restated per million tokens.
    act(() => button('Search').click());
    await settle();
    expect(requests('GET', /\/price-observations\?/)[0][0]).toBe(`/api/admin/v1/organizations/${ORG}/catalog/price-observations?q=anthropic.claude&page_size=20`);
    act(() => button('Use').click());
    // Tool calling is the admin's choice on Bedrock: off by default.
    expect((document.getElementById('add-anthropic-claude-tools') as HTMLInputElement).checked).toBe(false);
    expect((document.getElementById('add-anthropic-claude-input') as HTMLInputElement).value).toBe('0.25');
    expect((document.getElementById('add-anthropic-claude-output') as HTMLInputElement).value).toBe('1.25');
    expect(container.textContent).toContain('From aws-price-list:bedrock: Claude 3 Haiku');

    accounts = [{ id: 'b', release_id: 'rel-2', adapter_instance_key: 'bedrock-123456789012', family: 'bedrock', deployment_count: 1 }];
    act(() => button('Add bedrock-123456789012 and activate').click());
    await settle();
    const [[, create]] = requests('POST', /\/catalog\/releases$/);
    const manifest = JSON.parse(String((create as RequestInit).body));
    // The active release, plus the account.
    expect(manifest.providers).toEqual([...baseManifest.providers, { adapter_instance_key: 'bedrock-123456789012', family: 'bedrock' }]);
    expect(manifest.deployments[1]).toMatchObject({ name: 'bedrock-123456789012-anthropic.claude', model: 'anthropic.claude', location: 'us-east-2' });
    expect(manifest.deployments[1].capabilities[0].tools).toBeUndefined();
    expect(manifest.prices[1]).toMatchObject({ deployment: 'bedrock-123456789012-anthropic.claude', operation: 'chat', input_minor_per_token: 25, output_minor_per_token: 125, source: 'aws-price-list:bedrock', source_version: 'Claude 3 Haiku', cached_input_minor_per_token: 25, confidence: 'conservative' });
    // The list publishes no cached input price: input stands in, an upper bound.
    expect(manifest.routes.slice(1)).toEqual([
      { alias: 'haiku', operation: 'chat', deployment: 'bedrock-123456789012-anthropic.claude' },
    ]);
    // Activated at the version the active release was read at.
    const [[activateUrl, activate]] = requests('POST', /\/activate$/);
    expect(activateUrl).toBe(`/api/admin/v1/organizations/${ORG}/catalog/releases/rel-2/activate`);
    expect(new Headers((activate as RequestInit).headers).get('If-Match')).toBe('"v3"');
    expect(container.textContent).toContain('Added bedrock-123456789012 with one model');
    // Now declared, the connection can be saved for it.
    expect(button('Save for bedrock-123456789012')).toBeDefined();
  });

  // Converse and the OpenAI-compatible endpoint each answer for their family.
  const answerByFamily = (mantle: unknown) => {
    const answer = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/onboarding/verify') && JSON.parse(String(init?.body)).family === 'bedrock-mantle') return json(mantle);
      return answer(url, init);
    });
  };

  it('connects AWS as one connection: Converse and the OpenAI-compatible endpoint, added and saved together', async () => {
    const price = { source: 'aws-price-list:bedrock', item: 'X', currency: 'USD', input: '1', output: '2', cached_input: '1', cached_input_assumed: true, exact: false };
    verified = { ...connected, models: [{ model: 'anthropic.claude', display_name: null, price }, { model: 'qwen.qwen3-32b-v1:0', display_name: null, price }] };
    answerByFamily({ status: 'connected', message: 'The gateway signed in and can see 2 models.', model_count: 2, models: [{ model: 'qwen.qwen3-32b', display_name: null, price }, { model: 'zai.glm-5', display_name: null, price }], region: 'us-east-2' });
    await verifyAws();
    // One check, of both endpoints, with the same role.
    expect(Array.from(container.querySelectorAll('button')).filter(node => node.textContent?.startsWith('Verify connection'))).toHaveLength(1);
    expect(verifyBodies()).toEqual([
      { adapter_instance_key: 'bedrock-123456789012', family: 'bedrock', credential: { role_arn: 'arn:aws:iam::123456789012:role/QucelerateGateway' } },
      { adapter_instance_key: ['bedrock-mantle', '123456789012'].join('-'), family: 'bedrock-mantle', credential: { role_arn: 'arn:aws:iam::123456789012:role/QucelerateGateway' } },
    ]);
    // One list: a model both serve once, through Converse; the endpoint's own marked.
    const listed = Array.from(container.querySelectorAll('[aria-label="Models"] .check-option')).map(node => node.textContent);
    expect(listed).toEqual(['anthropic.claude', 'qwen.qwen3-32b-v1:0', 'zai.glm-5 · OpenAI-compatible endpoint']);
    expect(container.textContent).toContain('Also one model only Bedrock’s OpenAI-compatible endpoint serves');

    act(() => button('Select all 3').click());
    const mantleKey = ['bedrock-mantle', '123456789012'].join('-');
    act(() => button(`Add bedrock-123456789012 and ${mantleKey} and activate`).click());
    await settle();
    const [[, create]] = requests('POST', /\/catalog\/releases$/);
    const manifest = JSON.parse(String((create as RequestInit).body));
    expect(manifest.providers.slice(1)).toEqual([
      { adapter_instance_key: 'bedrock-123456789012', family: 'bedrock' },
      { adapter_instance_key: mantleKey, family: 'bedrock-mantle' },
    ]);
    expect(manifest.deployments.slice(1).map((deployment: { adapter_instance_key: string; model: string }) => [deployment.adapter_instance_key, deployment.model])).toEqual([
      ['bedrock-123456789012', 'anthropic.claude'],
      ['bedrock-123456789012', 'qwen.qwen3-32b-v1:0'],
      [mantleKey, 'zai.glm-5'],
    ]);
    expect(requests('POST', /\/catalog\/releases$/)).toHaveLength(1);

    // Both declared now: one save stores the role for both.
    act(() => button(`Save for bedrock-123456789012 and ${mantleKey}`).click());
    await settle();
    const saves = requests('PUT', /\/catalog\/credentials\//).map(([url]) => String(url));
    expect(saves).toEqual([
      `/api/admin/v1/organizations/${ORG}/catalog/credentials/bedrock-123456789012`,
      `/api/admin/v1/organizations/${ORG}/catalog/credentials/${mantleKey}`,
    ]);
    expect(container.textContent).toContain('Requests to their models now use this connection.');
  });

  it('adds the OpenAI-compatible endpoint to an AWS account already in the catalog', async () => {
    accounts = [{ id: 'b', release_id: 'rel-1', adapter_instance_key: 'bedrock-123456789012', family: 'bedrock', deployment_count: 1 }];
    answerByFamily({ status: 'connected', message: 'ok', model_count: 1, models: [{ model: 'zai.glm-5', display_name: null }], region: 'us-east-2' });
    await verifyAws();
    // The declared account can be saved, and the endpoint's models added.
    expect(button('Save for bedrock-123456789012')).toBeDefined();
    expect(Array.from(container.querySelectorAll('[aria-label="Models"] .check-option')).map(node => node.textContent)).toEqual(['zai.glm-5 · OpenAI-compatible endpoint']);
    expect(button(`Add ${['bedrock-mantle', '123456789012'].join('-')} and activate`)).toBeDefined();
  });

  it('connects Converse alone when the role cannot reach the OpenAI-compatible endpoint', async () => {
    answerByFamily({ status: 'failed', reason: 'access_denied', message: 'The role may not list these models.' });
    await verifyAws();
    expect(container.textContent).toContain('Bedrock’s OpenAI-compatible endpoint is not reachable');
    expect(container.textContent).toContain('The role may not list these models.');
    expect(container.textContent).toContain('update the stack');
    expect(Array.from(container.querySelectorAll('[aria-label="Models"] .check-option')).map(node => node.textContent)).toEqual(['anthropic.claude', 'us.amazon.nova-micro-v1:0']);
    expect(button('Add bedrock-123456789012 and activate')).toBeDefined();
  });

  // One Azure resource: each account's check answers for its family (D-060).
  const AZURE_RESOURCE = '/subscriptions/00000000-0000-4000-8000-000000000001/resourceGroups/rg/providers/Microsoft.CognitiveServices/accounts/Acme';
  const answerAzure = (openai: unknown, foundry: unknown) => {
    const answer = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/onboarding/verify')) return json(JSON.parse(String(init?.body)).family === 'azure-ai-foundry' ? foundry : openai);
      return answer(url, init);
    });
  };
  const verifyAzure = async (endpoint?: string) => {
    await render();
    act(() => button('Microsoft Azure').click());
    await settle();
    setInput('azure-resource', AZURE_RESOURCE);
    if (endpoint) setInput('azure-endpoint', endpoint);
    await submit(document.getElementById('azure-resource') as HTMLInputElement);
    setInput('azure-tenant', TENANT);
    act(() => button('Verify connection').click());
    await settle();
  };
  const azurePrice = { source: 'azure-retail-prices', item: 'X', currency: 'USD', input: '1', output: '2', cached_input: '1', cached_input_assumed: true, exact: false };
  const gpt = { model: 'gpt-6.1-sol', display_name: null, format: 'OpenAI', price: azurePrice };
  const claude = { model: 'claude-sonnet-5-5', display_name: null, format: 'Anthropic', price: azurePrice };
  const grok = { model: 'grok-4.7', display_name: null, format: 'xAI', price: azurePrice };

  it('connects a Foundry resource as one connection: OpenAI’s models through Azure OpenAI, the others through Foundry', async () => {
    answerAzure(
      { status: 'connected', message: 'ok', model_count: 2, models: [gpt, claude], resource_kind: 'AIServices' },
      { status: 'connected', message: 'ok', model_count: 3, models: [gpt, claude, grok], resource_kind: 'AIServices' },
    );
    await verifyAzure();
    // One check of the same directory and resource, at each family's endpoint.
    const credential = (endpoint: string) => ({ tenant_id: TENANT, endpoint, resource_id: AZURE_RESOURCE });
    expect(verifyBodies()).toEqual([
      { adapter_instance_key: 'azure-acme', family: 'azure-openai', credential: credential('https://acme.openai.azure.com') },
      { adapter_instance_key: 'azure-acme-foundry', family: 'azure-ai-foundry', credential: credential('https://acme.services.ai.azure.com') },
    ]);
    // One list, each model once, through the API that serves it.
    const listed = Array.from(container.querySelectorAll('[aria-label="Models"] .check-option')).map(node => node.textContent);
    expect(listed).toEqual(['gpt-6.1-sol', 'claude-sonnet-5-5 · Azure AI Foundry', 'grok-4.7 · Azure AI Foundry']);
    expect(container.textContent).toContain('Also 2 models of other providers (Claude, Grok, Mistral, …) that this Foundry resource serves');

    act(() => button('Select all 3').click());
    act(() => button('Add azure-acme and azure-acme-foundry and activate').click());
    await settle();
    const [[, create]] = requests('POST', /\/catalog\/releases$/);
    const manifest = JSON.parse(String((create as RequestInit).body));
    expect(manifest.providers.slice(1)).toEqual([
      { adapter_instance_key: 'azure-acme', family: 'azure-openai' },
      { adapter_instance_key: 'azure-acme-foundry', family: 'azure-ai-foundry' },
    ]);
    expect(manifest.deployments.slice(1).map((deployment: { adapter_instance_key: string; model: string }) => [deployment.adapter_instance_key, deployment.model])).toEqual([
      ['azure-acme', 'gpt-6.1-sol'],
      ['azure-acme-foundry', 'claude-sonnet-5-5'],
      ['azure-acme-foundry', 'grok-4.7'],
    ]);
    expect(requests('POST', /\/catalog\/releases$/)).toHaveLength(1);

    // One save: each account with its own endpoint.
    act(() => button('Save for azure-acme and azure-acme-foundry').click());
    await settle();
    expect(requests('PUT', /\/catalog\/credentials\//).map(([url, init]) => [String(url), JSON.parse(String((init as RequestInit).body))])).toEqual([
      [`/api/admin/v1/organizations/${ORG}/catalog/credentials/azure-acme`, credential('https://acme.openai.azure.com')],
      [`/api/admin/v1/organizations/${ORG}/catalog/credentials/azure-acme-foundry`, credential('https://acme.services.ai.azure.com')],
    ]);
  });

  it('connects a classic Azure OpenAI resource as Azure OpenAI alone', async () => {
    answerAzure(
      { status: 'connected', message: 'ok', model_count: 1, models: [gpt], resource_kind: 'OpenAI' },
      { status: 'failed', reason: 'unavailable', message: 'not reached' },
    );
    await verifyAzure();
    // Foundry is not checked, nor said to be unreachable.
    expect(verifyBodies().map(body => body.family)).toEqual(['azure-openai']);
    expect(container.textContent).not.toContain('Foundry on this resource is not reachable');
    expect(Array.from(container.querySelectorAll('[aria-label="Models"] .check-option')).map(node => node.textContent)).toEqual(['gpt-6.1-sol']);
    expect(button('Add azure-acme and activate')).toBeDefined();
  });

  it('keeps OpenAI’s models when Foundry cannot be reached, and says why', async () => {
    answerAzure(
      { status: 'connected', message: 'ok', model_count: 2, models: [gpt, claude], resource_kind: 'AIServices' },
      { status: 'failed', reason: 'authorization', message: 'The app may not list these models.' },
    );
    await verifyAzure();
    expect(container.textContent).toContain('Azure AI Foundry on this resource is not reachable');
    expect(container.textContent).toContain('The app may not list these models.');
    expect(container.textContent).toContain('Cognitive Services User on a Foundry resource');
    // Claude is not offered through Azure OpenAI, which cannot call it.
    expect(Array.from(container.querySelectorAll('[aria-label="Models"] .check-option')).map(node => node.textContent)).toEqual(['gpt-6.1-sol']);
  });

  it('uses a custom endpoint for Azure OpenAI and the matching one for Foundry', async () => {
    answerAzure(
      { status: 'connected', message: 'ok', model_count: 1, models: [gpt], resource_kind: 'AIServices' },
      { status: 'connected', message: 'ok', model_count: 1, models: [claude], resource_kind: 'AIServices' },
    );
    await verifyAzure('https://acme-ai.cognitiveservices.azure.com');
    expect(verifyBodies().map(body => body.credential.endpoint)).toEqual([
      'https://acme-ai.cognitiveservices.azure.com',
      'https://acme-ai.cognitiveservices.azure.com',
    ]);
  });

  it('offers a model only a profile calls through its profile', async () => {
    verified = { ...connected, models: [{ model: 'amazon.nova-micro-v1:0', display_name: null, availability: 'profile_only' }, { model: 'us.amazon.nova-micro-v1:0', display_name: null, availability: 'listed' }] };
    await verifyAws();
    expect(Array.from(container.querySelectorAll('[aria-label="Models"] .check-option')).map(node => node.textContent)).toEqual(['us.amazon.nova-micro-v1:0']);
  });

  it('accepts the agreements the added models need once the account is saved and checked', async () => {
    const price = { source: 'aws-price-list:bedrock', item: 'X', currency: 'USD', input: '1', output: '2', cached_input: '1', cached_input_assumed: true, exact: false };
    verified = { ...connected, models: [{ model: 'us.anthropic.claude-sonnet-5', display_name: null, price }, { model: 'us.amazon.nova-micro-v1:0', display_name: null, price }] };
    const key = 'bedrock-123456789012';
    let job = 'running';
    const sonnet = {
      model: 'anthropic.claude-sonnet-5', unblocks: ['us.anthropic.claude-sonnet-5'], deployments: [], agreement_required: true, offers_error: null, agreement: null,
      offers: [{ offer_id: 'offer-sonnet', rate_card: [], rate_card_region: null, rate_card_total: 0, legal_url: null, refund_policy: null, agreement_duration: null }],
    };
    // Another of the account's models needing one, not added now: not shown.
    const other = { ...sonnet, model: 'xai.grok-9', unblocks: ['xai.grok-9'], offers: [{ ...sonnet.offers[0], offer_id: 'offer-grok' }] };
    const answer = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/catalog/sync-jobs') && init?.method === 'POST') return json({ id: 'job-1', adapter_instance_key: key, status: 'queued' }, 201);
      if (url.endsWith('/catalog/sync-jobs/job-1')) return json({ id: 'job-1', adapter_instance_key: key, status: job });
      if (url.endsWith(`/catalog/agreements/${key}`)) return json({ adapter_instance_key: key, family: 'bedrock', permission: 'granted', models: [sonnet, other] });
      if (url.endsWith(`/catalog/agreements/${key}/accept`)) return json({ adapter_instance_key: key, results: [{ model: 'anthropic.claude-sonnet-5', offer_id: 'offer-sonnet', outcome: 'accepted', status: 'pending', reason: null, detail: null, provider_code: null }] });
      return answer(url, init);
    });
    await verifyAws();
    act(() => button('Select all').click());
    accounts = [{ id: 'b', release_id: 'rel-2', adapter_instance_key: key, family: 'bedrock', deployment_count: 2 }];
    act(() => button(`Add ${key} and activate`).click());
    await settle();
    // The check is polled on a timer from here on.
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      act(() => button(`Save for ${key}`).click());
      await settle();
      // Agreements are known from the account's first check: it is awaited.
      expect(container.textContent).toContain('checking which of the models you added need an agreement');
      job = 'succeeded';
      act(() => { vi.advanceTimersByTime(3_000); });
      await settle();
      const panel = container.querySelector(`[aria-label="Model agreements for ${key}"]`)!;
      expect(Array.from(panel.querySelectorAll('.data-row code')).map(node => node.textContent)).toContain('anthropic.claude-sonnet-5');
      expect(panel.textContent).not.toContain('xai.grok-9');
      expect((panel.querySelector('[aria-label="Accept anthropic.claude-sonnet-5"]') as HTMLInputElement).checked).toBe(true);
      act(() => button('Accept selected').click());
      act(() => button('Accept and subscribe').click());
      await settle();
      const [[, accept]] = requests('POST', /\/accept$/);
      expect(JSON.parse(String((accept as RequestInit).body))).toEqual({ models: [{ model: 'anthropic.claude-sonnet-5', offer_id: 'offer-sonnet' }], verify: false });
    } finally {
      vi.useRealTimers();
    }
  });

  it('chooses the added models once a later load lists them, when the first check did not start', async () => {
    const price = { source: 'aws-price-list:bedrock', item: 'X', currency: 'USD', input: '1', output: '2', cached_input: '1', cached_input_assumed: true, exact: false };
    verified = { ...connected, models: [{ model: 'us.anthropic.claude-sonnet-5', display_name: null, price }] };
    const key = 'bedrock-123456789012';
    const sonnet = {
      model: 'anthropic.claude-sonnet-5', unblocks: ['us.anthropic.claude-sonnet-5'], deployments: [], agreement_required: true, offers_error: null, agreement: null,
      offers: [{ offer_id: 'offer-sonnet', rate_card: [], rate_card_region: null, rate_card_total: 0, legal_url: null, refund_policy: null, agreement_duration: null }],
    };
    // Nothing recorded yet: the check that would record it did not start.
    let listed: unknown[] = [];
    const answer = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/catalog/sync-jobs') && init?.method === 'POST') {
        return json({ type: 'x', code: 'sync_job_running', title: 'Conflict', status: 409, detail: 'running', instance: '', request_id: 'r' }, 409);
      }
      if (url.endsWith(`/catalog/agreements/${key}`)) return json({ adapter_instance_key: key, family: 'bedrock', permission: 'granted', models: listed });
      return answer(url, init);
    });
    await verifyAws();
    act(() => button('Select all').click());
    accounts = [{ id: 'b', release_id: 'rel-2', adapter_instance_key: key, family: 'bedrock', deployment_count: 1 }];
    act(() => button(`Add ${key} and activate`).click());
    await settle();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      act(() => button(`Save for ${key}`).click());
      await settle();
      const panel = () => container.querySelector(`[aria-label="Model agreements for ${key}"]`)!;
      // Not "no agreements needed": the first load is before the check.
      expect(panel().textContent).toContain('Agreements not known yet');
      expect(panel().textContent).not.toContain('No agreements needed');
      listed = [sonnet];
      act(() => { vi.advanceTimersByTime(20_000); });
      await settle();
      expect((panel().querySelector('[aria-label="Accept anthropic.claude-sonnet-5"]') as HTMLInputElement).checked).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('says at once that no agreement is needed when the finished check lists none', async () => {
    const price = { source: 'aws-price-list:bedrock', item: 'X', currency: 'USD', input: '1', output: '2', cached_input: '1', cached_input_assumed: true, exact: false };
    verified = { ...connected, models: [{ model: 'us.amazon.nova-micro-v1:0', display_name: null, price }] };
    const key = 'bedrock-123456789012';
    const answer = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/catalog/sync-jobs') && init?.method === 'POST') return json({ id: 'job-1', adapter_instance_key: key, status: 'queued' }, 201);
      if (url.endsWith('/catalog/sync-jobs/job-1')) return json({ id: 'job-1', adapter_instance_key: key, status: 'succeeded' });
      if (url.endsWith(`/catalog/agreements/${key}`)) return json({ adapter_instance_key: key, family: 'bedrock', permission: 'granted', models: [] });
      return answer(url, init);
    });
    await verifyAws();
    act(() => button('Select all').click());
    accounts = [{ id: 'b', release_id: 'rel-2', adapter_instance_key: key, family: 'bedrock', deployment_count: 1 }];
    act(() => button(`Add ${key} and activate`).click());
    await settle();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
    try {
      act(() => button(`Save for ${key}`).click());
      await settle();
      const panel = container.querySelector(`[aria-label="Model agreements for ${key}"]`)!;
      expect(panel.textContent).toContain('No agreements needed');
      // And it stays settled: no reloads wait for models never listed.
      const loads = () => requests('GET', new RegExp(`/catalog/agreements/${key}$`)).length;
      const before = loads();
      act(() => { vi.advanceTimersByTime(120_000); });
      await settle();
      expect(loads()).toBe(before);
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([
    ['could not be started', 'not-started'],
    ['failed', 'failed'],
    ['has not finished', 'running'],
    ['could not be followed', 'unreachable'],
  ])('warns instead of saying no agreement is needed when the first check %s', async (said, how) => {
    const price = { source: 'aws-price-list:bedrock', item: 'X', currency: 'USD', input: '1', output: '2', cached_input: '1', cached_input_assumed: true, exact: false };
    verified = { ...connected, models: [{ model: 'us.anthropic.claude-sonnet-5', display_name: null, price }] };
    const key = 'bedrock-123456789012';
    const answer = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/catalog/sync-jobs') && init?.method === 'POST') {
        return how === 'not-started'
          ? json({ type: 'x', code: 'sync_job_running', title: 'Conflict', status: 409, detail: 'running', instance: '', request_id: 'r' }, 409)
          : json({ id: 'job-1', adapter_instance_key: key, status: 'queued' }, 201);
      }
      if (url.endsWith('/catalog/sync-jobs/job-1')) {
        return how === 'unreachable'
          ? json({ type: 'x', code: 'internal', title: 'Error', status: 500, detail: 'down', instance: '', request_id: 'r' }, 500)
          : json({ id: 'job-1', adapter_instance_key: key, status: how });
      }
      if (url.endsWith(`/catalog/agreements/${key}`)) return json({ adapter_instance_key: key, family: 'bedrock', permission: 'granted', models: [] });
      return answer(url, init);
    });
    await verifyAws();
    act(() => button('Select all').click());
    accounts = [{ id: 'b', release_id: 'rel-2', adapter_instance_key: key, family: 'bedrock', deployment_count: 1 }];
    act(() => button(`Add ${key} and activate`).click());
    await settle();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
    try {
      act(() => button(`Save for ${key}`).click());
      await settle();
      // A check still running is polled for its two minutes; the warning
      // shows as soon as the panel gives up on it.
      for (let tick = 0; tick < 45; tick += 1) {
        act(() => { vi.advanceTimersByTime(3_000); });
        await settle();
      }
      const panel = container.querySelector(`[aria-label="Model agreements for ${key}"]`)!;
      expect(panel.textContent).toContain('Agreements not known yet');
      expect(panel.textContent).toContain(said);
      expect(panel.textContent).toContain('Check now');
      expect(panel.textContent).not.toContain('No agreements needed');
    } finally {
      vi.useRealTimers();
    }
  });

  it('chooses every priced model at once, and clears them', async () => {
    const price = { source: 'aws-price-list:bedrock', item: 'Claude 3 Haiku', currency: 'USD', input: '0.25', output: '1.25', cached_input: '0.25', cached_input_assumed: true, exact: false };
    verified = { ...connected, models: connected.models.map(model => ({ ...model, price })) };
    await verifyAws();
    const boxes = () => Array.from(container.querySelectorAll<HTMLInputElement>('[aria-label="Models"] input'));
    act(() => button('Select all 2').click());
    expect(boxes().every(box => box.checked)).toBe(true);
    expect(container.textContent).toContain('2 models chosen');
    expect(button('Select all 2').disabled).toBe(true);
    act(() => button('Clear all').click());
    expect(boxes().some(box => box.checked)).toBe(false);
    expect(container.textContent).toContain('0 models chosen');
  });

  it('chooses every model at once where no model has a published price', async () => {
    await verifyAws();
    const boxes = () => Array.from(container.querySelectorAll<HTMLInputElement>('[aria-label="Models"] input'));
    expect(container.textContent).not.toContain('no published price');
    act(() => button('Select all 2').click());
    expect(boxes().every(box => box.checked)).toBe(true);
    expect(container.textContent).toContain('2 models chosen');
  });

  it('prices chosen models as verification found them, so all can be added with no editing', async () => {
    verified = {
      ...connected,
      models: [
        { model: 'anthropic.claude', display_name: 'Claude 3 Haiku', price: { source: 'aws-price-list:bedrock', item: 'Claude 3 Haiku', currency: 'USD', input: '0.25', output: '1.25', cached_input: '0.25', cached_input_assumed: true, exact: false } },
        { model: 'us.amazon.nova-micro-v1:0', display_name: 'Nova Micro' },
      ],
    };
    await verifyAws();
    // Select all takes only the priced model: nothing to edit.
    expect(container.textContent).toContain('One model has no published price');
    expect(container.textContent).toContain('us.amazon.nova-micro-v1:0 · no published price');
    act(() => button('Select all 1 priced').click());
    expect(container.textContent).toContain('One model chosen');
    expect(button('Add bedrock-123456789012 and activate').disabled).toBe(false);
    // The other is chosen on its own, open and needing a price.
    act(() => (Array.from(container.querySelectorAll<HTMLInputElement>('[aria-label="Models"] input'))[1]).click());
    const rows = Array.from(container.querySelectorAll<HTMLDetailsElement>('details.add-provider-model'));
    expect(rows.map(row => [row.open, row.querySelector('summary')?.textContent])).toEqual([
      [false, 'anthropic.claude 0.25 in / 1.25 out USD per million, from Claude 3 Haiku'],
      [true, 'us.amazon.nova-micro-v1:0 needs a price'],
    ]);
    expect(button('Add bedrock-123456789012 and activate').disabled).toBe(true);
    choose('us.amazon.nova-micro-v1:0');
    expect(button('Add bedrock-123456789012 and activate').disabled).toBe(false);
    act(() => button('Add bedrock-123456789012 and activate').click());
    await settle();
    const [[, create]] = requests('POST', /\/catalog\/releases$/);
    const manifest = JSON.parse(String((create as RequestInit).body));
    // Input standing in for cached input makes the published price an upper bound.
    expect(manifest.prices[1]).toMatchObject({ deployment: 'bedrock-123456789012-anthropic.claude', input_minor_per_token: 25, output_minor_per_token: 125, cached_input_minor_per_token: 25, source: 'aws-price-list:bedrock', source_version: 'Claude 3 Haiku', confidence: 'conservative' });
    expect(manifest.routes.slice(1)).toContainEqual({ alias: 'anthropic.claude', operation: 'chat', deployment: 'bedrock-123456789012-anthropic.claude' });
  });

  it('builds on a release activated meanwhile instead of replacing it', async () => {
    await verifyAws();
    choose('anthropic.claude');
    setInput('add-anthropic-claude-input', '0.25');
    setInput('add-anthropic-claude-output', '1.25');
    activation = () => json({ type: 'about:blank', title: 'Conflict', status: 409, code: 'version_conflict', detail: 'stale' }, 409);
    act(() => button('Add bedrock-123456789012 and activate').click());
    await settle();
    expect(container.textContent).toContain('Another release was activated meanwhile');
    activation = () => json({ release: { id: 'rel-2' }, activation_version: 5 });
    act(() => button('Add bedrock-123456789012 and activate').click());
    await settle();
    // The catalog is read again and a new release requested.
    expect(requests('GET', /\/manifest$/)).toHaveLength(2);
    const keys = requests('POST', /\/catalog\/releases$/).map(([, init]) => new Headers((init as RequestInit).headers).get('Idempotency-Key'));
    expect(keys).toHaveLength(2);
    expect(keys[0]).not.toBe(keys[1]);
    expect(container.textContent).toContain('Added bedrock-123456789012');
  });

  it('says what to fix before anything is sent', async () => {
    await verifyAws();
    choose('anthropic.claude');
    setInput('add-anthropic-claude-alias', 'smart');
    setInput('add-anthropic-claude-input', '0.25');
    setInput('add-anthropic-claude-output', 'lots');
    expect(container.textContent).toContain('Enter the output price per million tokens');
    expect(button('Add bedrock-123456789012 and activate').disabled).toBe(true);
    setInput('add-anthropic-claude-output', '1.25');
    act(() => button('Add bedrock-123456789012 and activate').click());
    await settle();
    // `smart` already routes chat in the active release.
    expect(container.textContent).toContain('The alias smart already routes chat; choose another.');
    expect(requests('POST', /\/catalog\/releases$/)).toHaveLength(0);
  });

  it('saves the connection for the account just added even if the catalog cannot be read again', async () => {
    await verifyAws();
    choose('anthropic.claude');
    setInput('add-anthropic-claude-input', '0.25');
    setInput('add-anthropic-claude-output', '1.25');
    accountsFail = true;
    act(() => button('Add bedrock-123456789012 and activate').click());
    await settle();
    expect(container.textContent).toContain('Added bedrock-123456789012 with one model');
    act(() => button('Save for bedrock-123456789012').click());
    await settle();
    expect(requests('PUT', /\/catalog\/credentials\/bedrock-123456789012$/)).toHaveLength(1);
  });

  it('holds the form still while a release is added', async () => {
    await verifyAws();
    choose('anthropic.claude');
    setInput('add-anthropic-claude-input', '0.25');
    setInput('add-anthropic-claude-output', '1.25');
    let answer: (response: Response) => void = () => undefined;
    activation = () => new Promise<Response>(resolve => { answer = resolve; });
    act(() => button('Add bedrock-123456789012 and activate').click());
    await settle();
    const fieldset = container.querySelector('.add-provider fieldset') as HTMLFieldSetElement;
    expect(fieldset.disabled).toBe(true);
    expect(fieldset.contains(document.getElementById('add-anthropic-claude-alias'))).toBe(true);
    expect(fieldset.contains(button('Search'))).toBe(true);
    await act(async () => { answer(json({ release: { id: 'rel-2' }, activation_version: 4 })); });
    await settle();
    expect(container.textContent).toContain('Added bedrock-123456789012');
  });
  const verifyAnswers = (models: string[]) => {
    const original = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => (
      url.includes('/onboarding/verify')
        ? json({ status: 'connected', message: `The gateway signed in and can see ${models.length} models.`, model_count: models.length, models: models.map(model => ({ model, display_name: null })) })
        : original(url, init)
    ));
  };
  const value = (id: string) => (document.getElementById(id) as HTMLInputElement).value;
  const addedManifest = () => JSON.parse(String((requests('POST', /\/catalog\/releases$/)[0][1] as RequestInit).body));

  it('connects an Anthropic account with an API key, checked before it is sent', async () => {
    verifyAnswers(['claude-sonnet-4-5']);
    await render();
    act(() => button('Anthropic').click());
    const input = document.getElementById('anthropic-key') as HTMLInputElement;
    expect(input.type).toBe('password');
    expect(input.required).toBe(true);
    expect(container.textContent).toContain('Stored encrypted');
    expect(container.textContent).toContain('with a spend limit');
    // Nothing to check until there is a key.
    expect(button('Verify connection')).toBeUndefined();
    setInput('anthropic-key', 'sk-ant api03');
    expect(container.textContent).toContain('Remove spaces and line breaks.');
    expect(button('Verify connection')).toBeUndefined();
    setInput('anthropic-key', 'sk-ant-admin01-abc');
    expect(container.textContent).toContain('Admin API key');
    expect(button('Verify connection')).toBeUndefined();
    setInput('anthropic-key', ' sk-ant-api03-secret ');
    await settle();
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()).toEqual([{ adapter_instance_key: 'anthropic-main', family: 'anthropic', credential: { api_key: 'sk-ant-api03-secret' } }]);
    // The key is never shown back.
    expect(container.textContent).not.toContain('sk-ant-api03-secret');
    expect(container.textContent).toContain('Connected.');

    // No price list: the price is entered, with cache reads and writes but
    // no reasoning price.
    choose('claude-sonnet-4-5');
    expect(button('Search')).toBeUndefined();
    expect(container.textContent).toContain('Anthropic and OpenAI publish no machine-readable price list: enter the model’s list price.');
    expect(value('add-claude-sonnet-4-5-cached')).toBe('');
    expect(document.getElementById('add-claude-sonnet-4-5-reasoning')).toBeNull();
    expect(container.textContent).toContain('Anthropic counts thinking as output, so there is no reasoning price.');
    setInput('add-claude-sonnet-4-5-input', '3');
    setInput('add-claude-sonnet-4-5-output', '15');
    setInput('add-claude-sonnet-4-5-cached', '0.3');
    // A five-minute cache write follows 1.25 times input.
    expect(value('add-claude-sonnet-4-5-cache-write')).toBe('3.75');
    // A chat batch, at half the price until another is entered.
    const batch = Array.from(container.querySelectorAll('.check-option')).find(node => node.textContent === 'Chat batch')?.querySelector('input') as HTMLInputElement;
    act(() => batch.click());
    expect(value('add-claude-sonnet-4-5-batch-input')).toBe('1.5');
    expect(value('add-claude-sonnet-4-5-batch-output')).toBe('7.5');
    // Tool calling, on by default for Anthropic.
    const tools = document.getElementById('add-claude-sonnet-4-5-tools') as HTMLInputElement;
    expect(tools.checked).toBe(true);
    act(() => button('Add anthropic-main and activate').click());
    await settle();
    const manifest = addedManifest();
    expect(manifest.deployments.at(-1).capabilities.map((capability: { tools?: boolean }) => capability.tools)).toEqual([true, true]);
    expect(manifest.providers.at(-1)).toEqual({ adapter_instance_key: 'anthropic-main', family: 'anthropic' });
    expect(manifest.deployments.at(-1).capabilities.map((capability: { operation: string }) => capability.operation)).toEqual(['chat', 'chat_batch']);
    expect(manifest.prices.slice(1)).toMatchObject([
      { operation: 'chat', input_minor_per_token: 300, output_minor_per_token: 1500, cached_input_minor_per_token: 30, reasoning_minor_per_token: 0, other_minor_per_token: 375, source: 'admin', confidence: 'known' },
      // Half of 3.75 per million rounds up to a whole unit per token.
      { operation: 'chat_batch', input_minor_per_token: 150, output_minor_per_token: 750, cached_input_minor_per_token: 15, reasoning_minor_per_token: 0, other_minor_per_token: 188, confidence: 'conservative' },
    ]);
    expect(manifest.routes.slice(1)).toEqual([
      { alias: 'claude-sonnet-4-5', operation: 'chat', deployment: 'anthropic-main-claude-sonnet-4-5' },
      { alias: 'claude-sonnet-4-5', operation: 'chat_batch', deployment: 'anthropic-main-claude-sonnet-4-5' },
    ]);
  });

  it('connects an OpenAI project, with reasoning charged at the output price unless priced', async () => {
    // The active release declares openai-main already.
    accounts = [{ id: 'o', release_id: 'rel-1', adapter_instance_key: 'openai-main', family: 'openai', deployment_count: 1 }];
    verifyAnswers(['gpt-5', 'text-embedding-3-small']);
    await render();
    act(() => button('OpenAI').click());
    expect(button('Verify connection')).toBeUndefined();
    setInput('openai-key', 'sk-admin-abc');
    expect(container.textContent).toContain('Admin key');
    setInput('openai-key', 'sk-proj-secret');
    // The suggested name waits for the catalog's account names.
    expect(button('Verify connection').disabled).toBe(true);
    await settle();
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()).toEqual([{ adapter_instance_key: 'openai-main-2', family: 'openai', credential: { api_key: 'sk-proj-secret' } }]);
    choose('gpt-5');
    expect(button('Search')).toBeUndefined();
    expect(container.textContent).toContain('Anthropic and OpenAI publish no machine-readable price list');
    setInput('add-gpt-5-input', '1.25');
    setInput('add-gpt-5-output', '10');
    // Reasoning is empty: zero, charged at the output price, and not tied to it.
    expect(value('add-gpt-5-reasoning')).toBe('');
    expect(container.textContent).toContain('Empty or 0: reasoning tokens are charged at the output price');
    setInput('add-gpt-5-output', '12');
    expect(value('add-gpt-5-reasoning')).toBe('');
    setInput('add-gpt-5-output', '10');
    setInput('add-gpt-5-cached', '0.125');
    // On by default for OpenAI; the admin can turn it off.
    const tools = document.getElementById('add-gpt-5-tools') as HTMLInputElement;
    expect(tools.checked).toBe(true);
    act(() => tools.click());
    act(() => button('Add openai-main-2 and activate').click());
    await settle();
    expect(addedManifest().prices.at(-1)).toMatchObject({ deployment: 'openai-main-2-gpt-5', operation: 'chat', input_minor_per_token: 125, output_minor_per_token: 1000, cached_input_minor_per_token: 13, reasoning_minor_per_token: 0, confidence: 'conservative' });
    expect(addedManifest().deployments.at(-1).capabilities[0].tools).toBeUndefined();
  });

  it('accepts an OpenAI reasoning price of its own', async () => {
    accounts = [{ id: 'o', release_id: 'rel-1', adapter_instance_key: 'openai-main', family: 'openai', deployment_count: 1 }];
    verifyAnswers(['o3']);
    await render();
    act(() => button('OpenAI').click());
    setInput('openai-key', 'sk-proj-secret');
    await settle();
    act(() => button('Verify connection').click());
    await settle();
    choose('o3');
    setInput('add-o3-input', '2');
    setInput('add-o3-output', '8');
    setInput('add-o3-reasoning', 'x');
    expect(container.textContent).toContain('Enter the reasoning price per million tokens');
    setInput('add-o3-reasoning', '9');
    act(() => button('Add openai-main-2 and activate').click());
    await settle();
    expect(addedManifest().prices.at(-1)).toMatchObject({ operation: 'chat', output_minor_per_token: 800, reasoning_minor_per_token: 900 });
  });

  it('still offers Anthropic and OpenAI when cloud onboarding cannot be loaded', async () => {
    verifyAnswers(['claude-sonnet-4-5']);
    const original = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    let failing = true;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => (url.endsWith('/onboarding') && failing ? json({}, 500) : original(url, init)));
    await render();
    expect(Array.from(container.querySelectorAll('.cloud-choice')).map(node => node.querySelector('strong')?.textContent)).toEqual(['Anthropic', 'OpenAI']);
    // The failure is said where the clouds would be, not instead of the screen.
    expect(container.textContent).toContain('The cloud onboarding could not be loaded.');
    expect(container.textContent).not.toContain('Cloud accounts (AWS, Azure, Google Cloud) are offered once');
    act(() => button('Anthropic').click());
    setInput('anthropic-key', 'sk-ant-api03-secret');
    await settle();
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[0]).toMatchObject({ adapter_instance_key: 'anthropic-main', family: 'anthropic' });
    // Trying again brings the clouds back.
    failing = false;
    act(() => button('Try again').click());
    await settle();
    expect(Array.from(container.querySelectorAll('.cloud-choice')).map(node => node.querySelector('strong')?.textContent)).toEqual(['Anthropic', 'OpenAI', 'Amazon Web Services', 'Microsoft Azure', 'Google Cloud']);
    expect(container.textContent).not.toContain('could not be loaded');
  });

  it('suggests a free name when the default account name is taken', async () => {
    accounts = [{ id: 'a', release_id: 'r', adapter_instance_key: 'anthropic-main', family: 'anthropic', deployment_count: 1 }];
    await render();
    act(() => button('Anthropic').click());
    setInput('anthropic-key', 'sk-ant-api03-secret');
    await settle();
    const select = document.getElementById('connect-key') as HTMLSelectElement;
    expect(Array.from(select.options).map(option => option.textContent)).toEqual(['New: anthropic-main-2', 'anthropic-main']);
    expect(select.value).toBe('');
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[0].adapter_instance_key).toBe('anthropic-main-2');
    // Choosing the existing account replaces its key.
    act(() => {
      select.value = 'anthropic-main';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    act(() => button('Verify connection').click());
    await settle();
    expect(verifyBodies()[1].adapter_instance_key).toBe('anthropic-main');
    act(() => button('Save for anthropic-main').click());
    await settle();
    const [[, init]] = requests('PUT', /\/catalog\/credentials\/anthropic-main$/);
    expect(JSON.parse(String((init as RequestInit).body))).toEqual({ api_key: 'sk-ant-api03-secret' });
  });
});
