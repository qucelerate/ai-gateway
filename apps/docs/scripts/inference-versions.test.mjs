import test from 'node:test';
import assert from 'node:assert/strict';
import { publishedInferenceVersions, inferenceReferenceErrors } from './inference-versions.mjs';

const mixed = publishedInferenceVersions({
  '/api/inference/v1/chat/completions': {},
  '/api/inference/v2/bound/chat/completions/stream': {},
});
const exists = name => name === 'inference-v1.json';

test('published v1 and additive v2 references are both valid', () => {
  assert.deepEqual([...mixed], ['v1', 'v2']);
  assert.deepEqual(inferenceReferenceErrors('/api/inference/v1/chat/completions and /api/inference/v2/bound/chat/completions/stream; /openapi/inference-v1.json', mixed, exists), []);
});
test('an unsupported v3 reference is refused even with multiple published versions', () => {
  assert.match(inferenceReferenceErrors('/api/inference/v3/chat/completions', mixed, exists)[0], /v3.*published versions are v1, v2/);
});
test('v2 references are refused when only v1 is actually published', () => {
  const legacy = publishedInferenceVersions({'/api/inference/v1/models': {}});
  assert.equal(inferenceReferenceErrors('/api/inference/v2/bound/chat/completions/stream', legacy, exists).length, 1);
});
test('a missing or incorrectly named OpenAPI artifact is refused', () => {
  for (const missing of ['inference-v2.json', 'inference-typo.json']) {
    assert.match(inferenceReferenceErrors(`/openapi/${missing}`, mixed, exists)[0], /which is not published/);
  }
});
test('a contract without a published inference version is refused', () => {
  assert.throws(() => publishedInferenceVersions({}), /no published inference version/);
  assert.throws(() => publishedInferenceVersions({'/api/admin/v1/models': {}}), /no published inference version/);
});
