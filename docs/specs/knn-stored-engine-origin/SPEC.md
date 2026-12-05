# Preserve genuinely omitted stored vector engines

Existing descriptors can contain an explicit HNSW method whose engine token is
absent. The native reader treats that omission as its historical implicit
engine. Serializing a stored mapping during an unrelated update must not assign
a different engine label, discard accepted method parameters, or turn an
implicit field into an explicit engine opt-in. New-format admission is separate.

## Acceptance criteria

- AC-1: loading genuine engine-omitted stored fields and performing an unrelated
  mapping update retains engine omission and every method parameter. Cover
  root, nested/object and multi-field positions. Explicit stored labels stay
  explicit; no native segment bytes change.
- AC-2: public GET/PUT echoes of those fields, subject to existing encoder admission, remain accepted and preserve their
  stored interpretation. Equal field merges retain storage provenance;
  changed immutable methods still refuse atomically. Historical binary-encoder
  echoes retain their existing refusal; unrelated updates preserve their metadata. Test effective reader
  mapping metadata before/after through actual HTTP.
- AC-3: public fresh mapping parsing does not inherit trusted stored provenance,
  including callers that pass ParseOptions::STORED. Existing fresh encoder and
  validation refusals remain. This change does not redefine the public default
  or add Faiss files/model interoperability.
- AC-4: the origin marker is internal and never persisted as a new mapper,
  optional metadata or format version. Walk borrowed mapper trees; no expanded
  field-name prefix allocation. Leaf equality ignores the marker while
  merges retain the stored field origin. A leaf flag avoids growing the method
  value carried by every mapper parameter.
- AC-5: real observed red/green, affected parser/merge/dependent tests,
  whole-diff mutations, complete local/hosted checks and required independent
  and automated review precede merge. Report operation/byte deltas for echo,
  unrelated updates and refused method changes. Legacy template materialization
  keeps its current semantics and binary refusal; fresh-Faiss admission is a
  separate spec.
