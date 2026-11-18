'use strict';
// Records tests/fixtures/keep-alongside.v1.json from noevia-core's own llamacpp-manager.cjs keepAlongside:
//
//   node crates/framing-reasoner/tools/gen-keep-fixtures.cjs <noevia-core>/server > crates/framing-reasoner/tests/fixtures/keep-alongside.v1.json
//
// Each row, synthetic data only, is one keepAlongside call:
//   env          the env it reads (the process env when processEnv, else a plain object passed in)
//   embedding    null (no embedding configuration installed) or { active, next } as the installed
//                configuration answers them (each null or { model, baseUrl })
//   rerank       null (no reranker settings installed) or { effectiveEnv } they answer
//   processEnv   true: the env is the process env and keepAlongside() is called with no argument
//   keep         the list it returned
// Every keepAlongside assertion of inference-budget.test.cjs and embedding-config-1636.test.cjs is a
// row (prefix test_). The sha256 of every source keepAlongside reads goes into the fixture.
const path = require('node:path');
const fs = require('node:fs');
const crypto = require('node:crypto');

const dir = process.argv[2];
if (!dir) { process.stderr.write('usage: gen-keep-fixtures.cjs <noevia-core>/server\n'); process.exit(2); }
const { keepAlongside } = require(path.resolve(dir, 'llamacpp-manager.cjs'));
const embeddingConfig = require(path.resolve(dir, 'embedding-config.cjs'));
const rerankSettings = require(path.resolve(dir, 'rerank-settings.cjs'));

const SOURCES = ['llamacpp-manager.cjs', 'embedding-config.cjs', 'rerank-settings.cjs', 'rerank-target.cjs'];
const sources = Object.fromEntries(SOURCES.map(f => [f, crypto.createHash('sha256').update(fs.readFileSync(path.join(dir, f))).digest('hex')]));

const ENGINE = 'http://qa-engine:8080/v1';
const RR = { NOEVIA_FEATURE_RAG_RERANK: '1', RERANK_MODEL: 'qa-reranker', INFERENCE_BASE_URL: ENGINE, EMBEDDING_BASE_URL: 'http://qa-embed:8080/v1' };
const SHARED = { ...RR, RERANK_BASE_URL: ENGINE, RERANK_SHARED_ENGINE: 'allow' };
const t = (model, baseUrl = null) => ({ model, baseUrl });

const R = (name, env, extra = {}) => ({ name, env, embedding: null, rerank: null, processEnv: false, ...extra });
const rows = [
  // inference-budget.test.cjs 'only models the engine itself serves are kept beside the chat model'
  R('test_embeddings_own_sidecar', { EMBEDDING_MODEL: 'nomic', EMBEDDING_BASE_URL: 'http://embed:8080/v1' }),
  R('test_embeddings_on_engine', { EMBEDDING_MODEL: 'nomic' }),
  ...(() => {
    const rr = { NOEVIA_FEATURE_RAG_RERANK: '1', RERANK_MODEL: 'reranker', INFERENCE_BASE_URL: 'http://llama:8080/v1', EMBEDDING_BASE_URL: 'http://embed:8080/v1' };
    return [
      R('test_rerank_refused_on_shared_engine', { ...rr, RERANK_BASE_URL: 'http://llama:8080/v1' }),
      R('test_rerank_own_sidecar', { ...rr, RERANK_BASE_URL: 'http://rerank:8080/v1' }),
      R('test_rerank_shared_allowed', { ...rr, RERANK_BASE_URL: 'http://llama:8080/v1', RERANK_SHARED_ENGINE: 'allow' }),
    ];
  })(),
  // embedding-config-1636.test.cjs: without a configuration the environment decides; with one
  // (the real createEmbeddingConfig, a sidecar re-index target) only engine targets are kept.
  R('test_1636_no_config_env_decides', { EMBEDDING_MODEL: 'nomic' }),
  R('test_1636_config_only_engine_targets', { EMBEDDING_MODEL: 'ignored', EMBEDDING_BASE_URL: 'http://embed:8080/v1' }, { embedding: 'real1636' }),

  // (a) the installed embedding configuration
  R('config_active_only_engine', {}, { embedding: { active: t('qa-embed-a'), next: null } }),
  R('config_active_only_sidecar', {}, { embedding: { active: t('qa-embed-a', 'http://qa-embed:8080/v1'), next: null } }),
  R('config_active_next_engine', {}, { embedding: { active: t('qa-embed-a'), next: t('qa-embed-b') } }),
  R('config_next_own_base_url', {}, { embedding: { active: t('qa-embed-a'), next: t('qa-embed-b', 'http://qa-embed-next:8080/v1') } }),
  R('config_active_sidecar_next_engine', {}, { embedding: { active: t('qa-embed-a', 'http://qa-embed:8080/v1'), next: t('qa-embed-b') } }),
  R('config_both_sidecars_env_ignored', { EMBEDDING_MODEL: 'qa-env-model' }, { embedding: { active: t('qa-embed-a', 'http://x:1/v1'), next: t('qa-embed-b', 'http://y:1/v1') } }),
  R('config_empty_base_url_is_engine', {}, { embedding: { active: t('qa-embed-a', ''), next: null } }),
  R('config_default_dropped', {}, { embedding: { active: t('default'), next: t('qa-embed-b') } }),
  R('config_same_model_twice', {}, { embedding: { active: t('qa-embed-a'), next: t('qa-embed-a') } }),
  R('config_overrides_env_base_url', { EMBEDDING_BASE_URL: 'http://qa-embed:8080/v1', EMBEDDING_MODEL: 'qa-env' }, { embedding: { active: t('qa-embed-a'), next: null } }),
  // (b) the environment
  R('env_nothing', {}),
  R('env_base_url_set', { EMBEDDING_BASE_URL: 'http://qa-embed:8080/v1', EMBEDDING_MODEL: 'qa-embed' }),
  R('env_base_url_blank', { EMBEDDING_BASE_URL: ' \t ﻿ ', EMBEDDING_MODEL: 'qa-embed' }),
  R('env_base_url_empty', { EMBEDDING_BASE_URL: '', EMBEDDING_MODEL: 'qa-embed' }),
  R('env_embed_model_fallback', { EMBED_MODEL: 'qa-embed-legacy' }),
  R('env_embedding_model_wins', { EMBEDDING_MODEL: 'qa-embed', EMBED_MODEL: 'qa-embed-legacy' }),
  R('env_empty_embedding_model_falls_back', { EMBEDDING_MODEL: '', EMBED_MODEL: 'qa-embed-legacy' }),
  R('env_default_dropped', { EMBEDDING_MODEL: 'default' }),
  R('env_default_not_trimmed', { EMBEDDING_MODEL: ' default ' }),
  R('env_nul_split', { EMBEDDING_MODEL: 'qa-a\u0000\u0000default\u0000qa-b\u0000' }),
  R('env_model_untrimmed', { EMBEDDING_MODEL: ' qa-embed ' }),
  // (c) the reranker
  R('rerank_shared_allowed', SHARED),
  R('rerank_shared_allow_case', { ...SHARED, RERANK_SHARED_ENGINE: ' ALLOW ' }),
  R('rerank_shared_refused', { ...SHARED, RERANK_SHARED_ENGINE: '' }),
  R('rerank_own_sidecar', { ...SHARED, RERANK_BASE_URL: 'http://qa-rerank:8080/v1' }),
  R('rerank_disabled', { ...SHARED, NOEVIA_FEATURE_RAG_RERANK: 'false' }),
  R('rerank_no_model', { ...SHARED, RERANK_MODEL: '  ' }),
  R('rerank_tei_default_url', { ...RR, RERANK_BACKEND: 'tei', RERANK_SHARED_ENGINE: 'allow' }),
  R('rerank_unknown_backend', { ...SHARED, RERANK_BACKEND: 'grpc' }),
  R('rerank_model_manager_origin', { ...SHARED, INFERENCE_BASE_URL: '', MODEL_MANAGER_BASE_URL: 'http://QA-Engine:8080' }),
  R('rerank_and_embedding_on_engine', { ...SHARED, EMBEDDING_BASE_URL: '', EMBEDDING_MODEL: 'qa-embed' }),
  R('rerank_and_config', SHARED, { embedding: { active: t('qa-embed-a'), next: t('qa-embed-b') } }),
  // reranker settings installed: their effectiveEnv decides only for the process env
  R('settings_process_env_shared', SHARED, { processEnv: true, rerank: { effectiveEnv: SHARED } }),
  R('settings_process_env_moved', SHARED, { processEnv: true, rerank: { effectiveEnv: { ...SHARED, RERANK_BASE_URL: 'http://192.168.1.50:8080/v1' } } }),
  R('settings_process_env_enables', { ...SHARED, NOEVIA_FEATURE_RAG_RERANK: 'false' }, { processEnv: true, rerank: { effectiveEnv: SHARED } }),
  R('settings_process_env_embedding_from_env', { EMBEDDING_MODEL: 'qa-embed' }, { processEnv: true, rerank: { effectiveEnv: { ...SHARED, EMBEDDING_MODEL: 'qa-other' } } }),
  R('settings_absent_process_env', SHARED, { processEnv: true }),
  R('settings_plain_env_ignored', SHARED, { rerank: { effectiveEnv: { ...SHARED, RERANK_BASE_URL: 'http://192.168.1.50:8080/v1' } } }),
  R('settings_plain_env_not_enabled', { ...SHARED, NOEVIA_FEATURE_RAG_RERANK: '' }, { rerank: { effectiveEnv: SHARED } }),
];

function withProcessEnv(env, fn) {
  const saved = { ...process.env };
  for (const k of Object.keys(process.env)) delete process.env[k];
  Object.assign(process.env, env);
  try { return fn(); } finally {
    for (const k of Object.keys(process.env)) delete process.env[k];
    Object.assign(process.env, saved);
  }
}

const out = [];
for (const row of rows) {
  let embedding = row.embedding;
  if (embedding === 'real1636') {
    const c = embeddingConfig.createEmbeddingConfig({ env: { EMBEDDING_MODEL: 'on-engine' } });
    c.setNext({ model: 'sidecar-model', profile: 'embeddinggemma-2', baseUrl: 'http://embed-next:8080/v1' });
    const pick = (x) => (x ? { model: x.model, baseUrl: x.baseUrl ?? null } : null);
    embedding = { active: pick(c.active()), next: pick(c.next()) };
    embeddingConfig.install(c);
  } else if (embedding) {
    const e = embedding;
    embeddingConfig.install({ active: () => e.active, next: () => e.next });
  } else embeddingConfig.install(null);
  rerankSettings.install(row.rerank ? { effectiveEnv: () => row.rerank.effectiveEnv } : null);
  try {
    const keep = row.processEnv ? withProcessEnv(row.env, () => keepAlongside()) : keepAlongside({ ...row.env });
    out.push({ ...row, embedding, keep });
  } finally {
    embeddingConfig.install(null);
    rerankSettings.install(null);
  }
}

process.stdout.write(JSON.stringify({ version: 1, sources, rows: out }, null, 1) + '\n');
