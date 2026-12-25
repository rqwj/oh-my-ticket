import { test } from 'vitest'
import assert from 'node:assert/strict'
import { verifyAssets } from './verify-release-assets.mjs'

const sha256 = 'a'.repeat(64)
const draft = {
  tagName: 'v0.7.0', databaseId: 1234, isDraft: true,
  assets: [
    'omt-aarch64-apple-darwin-v0.7.0.tar.gz', 'SHA256SUMS',
    'Oh.My.Ticket_0.7.0_aarch64.app.tar.gz', 'Oh.My.Ticket_0.7.0_aarch64.dmg',
    'Oh.My.Ticket.NSH_0.7.0_aarch64.app.zip', 'Oh.My.Ticket.NSH_0.7.0_aarch64.app.zip.sha256',
    'dsh-oh-my-ticket-0.7.0.tgz',
  ].map(name => ({ name, size: 512, state: 'uploaded', digest: 'sha256:' + sha256 })),
}
const check = (value) => verifyAssets(value, draft.tagName, '1234', sha256)

test('the draft must contain exactly the DSH tarball built by this run', () => {
  for (const digest of [undefined, '', 'b'.repeat(64)]) {
    assert.throws(() => verifyAssets(draft, draft.tagName, '1234', digest))
  }
})

test('only the requested unpublished release may be promoted', () => {
  assert.doesNotThrow(() => check(draft))
  for (const change of [{ isDraft: false }, { databaseId: 4321 }, { tagName: 'v0.6.5' }]) {
    assert.throws(() => check({ ...draft, ...change }))
  }
})

test('every upload must be present once, complete and nonempty', () => {
  for (const item of draft.assets) {
    const others = draft.assets.filter(x => x !== item)
    const checkItems = (...items) => check({ ...draft, assets: [...others, ...items] })
    assert.throws(() => checkItems())
    assert.throws(() => checkItems(item, item))
    assert.throws(() => checkItems({ ...item, size: 0 }))
    assert.throws(() => checkItems({ ...item, state: 'open' }))
    assert.throws(() => checkItems({ ...item, name: 'old-' + item.name }))
  }
})

test('a previous or unfinished upload cannot ride along with a complete draft', () => {
  for (const state of ['uploaded', 'open']) {
    const extra = { name: 'dsh-oh-my-ticket-0.6.5.tgz', state, size: 32 }
    assert.throws(() => check({ ...draft, assets: [...draft.assets, extra] }))
  }
})
