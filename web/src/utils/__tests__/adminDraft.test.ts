import type { ManagedNode, SiteSettings } from '../admin'
import { describe, expect, it } from 'vitest'
import { nodeMetadata } from '../admin'
import {
  createNodeDraftSnapshot,
  isNodeDraftDirty,
  isSiteSettingsDirty,
  normalizeSiteSettings,
  shouldSyncNodeDraftFromServer,
} from '../adminDraft'
import { decideAdminDeparture, shouldWarnBeforeUnload } from '../authFlow'

function nodeFixture(overrides: Partial<ManagedNode> = {}): ManagedNode {
  return {
    id: 'node-1',
    name: 'Node One',
    region: 'SG',
    group: 'Asia',
    weight: 0,
    hidden: false,
    tags: 'SG<blue>',
    public_remark: 'Line 1\nLine 2',
    ipv4: '203.0.113.10',
    ipv6: '',
    price: 10,
    currency: 'USD',
    billing_cycle_days: 30,
    expired_at_unix_ms: null,
    auto_renewal: false,
    traffic_limit_bytes: 1024 ** 3,
    traffic_limit_type: 'sum',
    traffic_reset_day: 1,
    ...overrides,
  }
}

describe('admin draft comparison and server sync helpers', () => {
  it('treats freshly loaded and numerically equivalent node fields as clean', () => {
    const snapshot = createNodeDraftSnapshot(nodeFixture())
    expect(isNodeDraftDirty({
      draft: {
        ...snapshot.draft,
        weight: '0' as unknown as number,
        price: '10.0' as unknown as number,
      },
      expires: snapshot.expires,
      quotaGiB: '1',
      newTagText: '   ',
    }, snapshot)).toBe(false)
  })

  it('detects dirty node remarks, cleared numeric fields, and unadded tag text', () => {
    const snapshot = createNodeDraftSnapshot(nodeFixture())
    expect(isNodeDraftDirty({
      draft: {
        ...snapshot.draft,
        public_remark: 'Edited remark',
      },
      expires: snapshot.expires,
      quotaGiB: snapshot.quotaGiB,
      newTagText: '',
    }, snapshot)).toBe(true)

    expect(isNodeDraftDirty({
      draft: snapshot.draft,
      expires: snapshot.expires,
      quotaGiB: '',
      newTagText: '',
    }, snapshot)).toBe(true)

    expect(isNodeDraftDirty({
      draft: snapshot.draft,
      expires: snapshot.expires,
      quotaGiB: snapshot.quotaGiB,
      newTagText: '新标签',
    }, snapshot)).toBe(true)
  })

  it('tracks toggling automatic expiry extension as a metadata edit', () => {
    const snapshot = createNodeDraftSnapshot(nodeFixture())
    expect(isNodeDraftDirty({
      draft: { ...snapshot.draft, auto_extend_expiry: true },
      expires: snapshot.expires,
      quotaGiB: snapshot.quotaGiB,
      newTagText: '',
    }, snapshot)).toBe(true)
  })

  it('excludes read-only counters from the strict nodeMetadata write contract', () => {
    const metadata: ManagedNode = nodeFixture({
      auto_extend_expiry: true,
      billing_utc_offset_minutes: 480,
      traffic_limit_bytes: 1024,
    })
    const stateNode = {
      ...metadata,
      online: true,
      selected_traffic: {
        source: 'local' as const,
        status: 'ready' as const,
        used_bytes: 142,
        limit_bytes: 1024,
        up_bytes: 42,
        down_bytes: 100,
        percentage: 13.8,
      },
      disabled_at_ms: null,
      traffic_next_reset_unix_ms: 1_800_000_000_000,
      estimated_expiry_unix_ms: 1_800_000_000_000,
    }
    expect(nodeMetadata(stateNode)).toEqual(metadata)
    expect(nodeMetadata(stateNode)).not.toHaveProperty('selected_traffic')
    expect(nodeMetadata(stateNode)).not.toHaveProperty('online')
    expect(nodeMetadata(stateNode)).not.toHaveProperty('estimated_expiry_unix_ms')
    expect(nodeMetadata({ ...stateNode, traffic_reset_day: 29 }).traffic_reset_day).toBe(29)
  })

  it('preserves dirty drafts on background refreshes of the same node but syncs on switch or explicit reset', () => {
    expect(shouldSyncNodeDraftFromServer({
      incomingNodeId: 'node-1',
      loadedNodeId: 'node-1',
      hasUnsavedChanges: true,
      forceReset: false,
    })).toBe(false)

    expect(shouldSyncNodeDraftFromServer({
      incomingNodeId: 'node-1',
      loadedNodeId: 'node-1',
      hasUnsavedChanges: false,
      forceReset: false,
    })).toBe(true)

    expect(shouldSyncNodeDraftFromServer({
      incomingNodeId: 'node-1',
      loadedNodeId: 'node-1',
      hasUnsavedChanges: true,
      forceReset: true,
    })).toBe(true)

    expect(shouldSyncNodeDraftFromServer({
      incomingNodeId: 'node-2',
      loadedNodeId: 'node-1',
      hasUnsavedChanges: true,
      forceReset: false,
    })).toBe(true)
  })

  it('normalizes optional booleans for site settings dirty checks', () => {
    const raw: SiteSettings = {
      site_name: 'Senlun',
      private_site: true,
      agent_interval_seconds: 3,
      earth_view_mode: 'maps',
    }
    const baseline = normalizeSiteSettings(raw)
    expect(baseline.earth_view_mode).toBe('maps')
    expect(baseline.daily_exchange_rates).toBe(false)
    expect(isSiteSettingsDirty({ ...baseline }, baseline)).toBe(false)
    expect(isSiteSettingsDirty({
      ...baseline,
      site_name: 'Senlun Updated',
    }, baseline)).toBe(true)
  })

  it('gates departure and beforeunload strictly on active login and dirty state', () => {
    expect(decideAdminDeparture({
      loggedIn: true,
      stayingInSameContext: false,
      hasUnsavedChanges: true,
      busy: false,
    })).toBe('confirm')
    expect(decideAdminDeparture({
      loggedIn: true,
      stayingInSameContext: false,
      hasUnsavedChanges: true,
      busy: true,
    })).toBe('block')
    expect(decideAdminDeparture({
      loggedIn: true,
      stayingInSameContext: false,
      hasUnsavedChanges: false,
      busy: true,
    })).toBe('block')
    expect(decideAdminDeparture({
      loggedIn: false,
      stayingInSameContext: false,
      hasUnsavedChanges: true,
      busy: true,
    })).toBe('allow')
    expect(decideAdminDeparture({
      loggedIn: false,
      stayingInSameContext: false,
      hasUnsavedChanges: false,
      busy: true,
    })).toBe('allow')
    expect(shouldWarnBeforeUnload(true, true)).toBe(true)
    expect(shouldWarnBeforeUnload(true, false)).toBe(false)
    expect(shouldWarnBeforeUnload(false, true)).toBe(false)
  })
})
