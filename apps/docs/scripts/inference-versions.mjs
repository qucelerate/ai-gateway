// Version references are checked against the contract actually published beside
// the docs. Additive v2 operations can coexist with the existing v1 operations.
export function publishedInferenceVersions(paths) {
  const versions = new Set(Object.keys(paths).map(path =>
    /^\/api\/inference\/(v\d+)\//.exec(path)?.[1]).filter(Boolean));
  if (versions.size === 0) throw new Error('no published inference version');
  return versions;
}

export function inferenceReferenceErrors(line, versions, artifactExists) {
  const errors = [];
  for (const match of line.matchAll(/\/api\/inference\/(v\d+)\b/g)) {
    if (!versions.has(match[1])) errors.push(`names /api/inference/${match[1]}, but the published versions are ${[...versions].join(', ')}`);
  }
  for (const match of line.matchAll(/\/openapi\/([\w.-]+\.json)/g)) {
    if (!artifactExists(match[1])) errors.push(`links /openapi/${match[1]}, which is not published`);
  }
  return errors;
}
