#!/usr/bin/env python3
"""Recompute synthetic vectors with Python stdlib, never TS/Rust under test.

Inputs are bodyInput (prepared vectors), literal body bytes (wire-variant vectors),
frameInput metadata, tamper field/value pairs, and boundary prefix/repeat/suffix.
Existing expected hashes/frame bytes are ignored. Published numeric body inputs
are 0 and 0.25, whose Python/JS JSON spellings agree; this is not a general JS
number serializer or a production codec. --check performs no writes.
"""
import copy
import hashlib
import json
from pathlib import Path
import struct
import sys

DOMAIN = 'qucelerate-gateway/native-request-binding'
TEXT_FIELDS = ('method', 'operation', 'deploymentIssuer', 'organizationId',
               'serviceAccountId', 'apiKeyId', 'endUser', 'originalIdempotencyKey',
               'expectedEndUserVersion', 'deadlineMs')

def sha(raw):
    return hashlib.sha256(raw).hexdigest()

def frame(value):
    assert value['version'] == 1 and value['method'] == 'POST' and value['operation'] == 'chat.stream'
    fields = [DOMAIN.encode(), b'1'] + [value[k].encode('utf8') for k in TEXT_FIELDS]
    fields += [bytes.fromhex(value['bodySha256'])]
    raw = b''.join(struct.pack('>I', len(part)) + part for part in fields)
    return dict(frameHex=raw.hex(), frameSha256=sha(raw), frameBytes=len(raw))

def recompute(source):
    value = copy.deepcopy(source)
    assert value['format'] == 'native-binding-v1-synthetic' and value['domain'] == DOMAIN
    for vector in value['vectors']:
        if vector['prepared']:
            item = vector['bodyInput']
            request = dict(model=item['model'], messages=[dict(role=m['role'], content=m['content']) for m in item['messages']], temperature=item['temperature'], max_tokens=item['maxTokens'])
            vector['body'] = json.dumps(dict(admission_contract='native-binding-v1', request=request), ensure_ascii=False, separators=(',', ':'))
        body = vector['body'].encode('utf8')
        vector.update(bodyBytes=len(body), bodySha256=sha(body))
        vector['frameInput']['bodySha256'] = vector['bodySha256']
        vector.update(frame(vector['frameInput']))
    for change in value['tamperVariants']:
        metadata = value['vectors'][0]['frameInput'] | {change['field']: change['value']}
        change.update(frame(metadata))
    for limit in value['bodyLimits']:
        raw = (limit['bodyPrefix'] + 'x' * limit['repeatCount'] + limit['bodySuffix']).encode('utf8')
        limit.update(bodyBytes=len(raw), bodySha256=sha(raw), valid=len(raw) <= 65536)
    return (json.dumps(value, ensure_ascii=False, indent=2) + '\n').encode('utf8')

if __name__ == '__main__':
    directory = Path(__file__).resolve().parent
    source = directory / 'native-binding-v1.json'
    expected = recompute(json.loads(source.read_text()))
    pin = (sha(expected) + '\n').encode()
    if sys.argv[1:] == ['--check']:
        assert source.read_bytes() == expected, 'synthetic_vectors_need_recomputation'
        assert source.with_suffix('.sha256').read_bytes() == pin, 'synthetic_fixture_pin_mismatch'
    elif not sys.argv[1:]:
        source.write_bytes(expected)
        source.with_suffix('.sha256').write_bytes(pin)
    else:
        raise SystemExit('usage: recompute-native-binding-vectors.py [--check]')
