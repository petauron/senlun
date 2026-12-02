import type { ManagedNode } from '../admin'
import { describe, expect, it } from 'vitest'
import {
  buildNodeRegionFilterOptions,
  filterManagedNodes,
  formatActiveNodeFilterCriteria,
  formatNodeQuotaSummary,
  formatNodeRegionBadge,
  hasNodeRegion,
  NODE_DANGER_ACTION_ORDER,
  NODE_DANGER_ACTIONS,
  NODE_LIST_FILTER_OPTIONS,
  NODE_REGION_FILTER_ALL,
  NODE_REGION_FILTER_UNASSIGNED,
  resolveNodeRegion,
  resolveNodeSelection,
} from '../adminNodes'

function makeNode(overrides: Partial<ManagedNode> = {}): ManagedNode {
  return {
    id: '11111111-aaaa-bbbb-cccc-000000000001',
    name: 'Alpha SG',
    region: 'SG',
    group: 'Asia',
    weight: 0,
    hidden: false,
    disabled: false,
    tags: '',
    public_remark: 'Primary edge node',
    ipv4: '203.0.113.10',
    ipv6: '',
    price: 10,
    currency: 'USD',
    billing_cycle_days: 30,
    expired_at_unix_ms: null,
    auto_renewal: false,
    traffic_limit_bytes: 0,
    traffic_limit_type: 'sum',
    traffic_reset_day: 1,
    ...overrides,
  }
}

describe('adminNodes search, filter, selection, and danger action helpers', () => {
  const nodes = [
    makeNode({
      id: 'aa112233-0000-0000-0000-000000000001',
      name: 'Alpha SG',
      region: 'SG',
      group: 'Asia',
      public_remark: 'Primary Singapore edge',
    }),
    makeNode({
      id: 'bb445566-0000-0000-0000-000000000002',
      name: 'Beta JP',
      region: 'JP',
      group: 'Asia',
      hidden: true,
      public_remark: 'Hidden staging box',
    }),
    makeNode({
      id: 'cc778899-0000-0000-0000-000000000003',
      name: 'Gamma US',
      region: 'US',
      group: 'Americas',
      disabled: true,
      public_remark: 'Disabled edge relay',
    }),
  ]

  it('filters strictly on real ManagedNode fields without synthetic online status', () => {
    expect(NODE_LIST_FILTER_OPTIONS.map(opt => opt.value)).toEqual([
      'all',
      'hidden',
      'disabled',
    ])
    expect(filterManagedNodes(nodes, '', 'all')).toHaveLength(3)
    expect(filterManagedNodes(nodes, '', 'hidden').map(n => n.id)).toEqual([nodes[1]!.id])
    expect(filterManagedNodes(nodes, '', 'disabled').map(n => n.id)).toEqual([nodes[2]!.id])
  })

  it('keeps dashboard weight order through filters and optionally puts offline nodes last', () => {
    const fleet = [
      makeNode({
        id: 'c',
        name: 'Edge SG C',
        weight: 10,
        online: true,
      }),
      makeNode({
        id: 'b',
        name: 'Edge SG B',
        weight: -5,
        online: false,
      }),
      makeNode({
        id: 'a',
        name: 'Edge SG A',
        weight: 10,
        online: true,
      }),
      makeNode({
        id: 'd',
        name: 'Edge JP',
        region: 'JP',
        weight: 0,
        online: true,
      }),
      makeNode({
        id: 'e',
        name: 'Edge SG E',
        weight: 0,
        hidden: true,
        online: true,
      }),
      makeNode({
        id: 'f',
        name: 'Edge SG F',
        weight: -1,
        disabled: true,
      }),
    ]
    expect(filterManagedNodes(fleet, '', 'all').map(node => node.id)).toEqual(['b', 'f', 'd', 'e', 'a', 'c'])
    expect(filterManagedNodes(fleet, 'edge', 'all', 'region:SG', true).map(node => node.id)).toEqual(['e', 'a', 'c', 'b', 'f'])
    expect(fleet.map(node => node.id)).toEqual(['c', 'b', 'a', 'd', 'e', 'f'])
  })

  it('searches across name, group, region, public_remark, and id prefix case-insensitively', () => {
    expect(filterManagedNodes(nodes, 'beta', 'all').map(n => n.id)).toEqual([nodes[1]!.id])
    expect(filterManagedNodes(nodes, 'americas', 'all').map(n => n.id)).toEqual([nodes[2]!.id])
    expect(filterManagedNodes(nodes, 'sg', 'all').map(n => n.id)).toEqual([nodes[0]!.id])
    expect(filterManagedNodes(nodes, 'staging', 'all').map(n => n.id)).toEqual([nodes[1]!.id])
    expect(filterManagedNodes(nodes, 'cc7788', 'all').map(n => n.id)).toEqual([nodes[2]!.id])
    // Non-prefix ID substrings should not accidentally match unrelated nodes.
    expect(filterManagedNodes(nodes, '445566', 'all')).toEqual([])
  })

  it('resolves desktop default, mobile list state, valid deep links, and explicit missing deep links without silent fallback', () => {
    expect(resolveNodeSelection({
      nodes,
      queryNodeId: null,
      isDesktop: true,
    })).toEqual({
      mode: 'selected',
      node: nodes[0],
    })

    expect(resolveNodeSelection({
      nodes,
      queryNodeId: null,
      isDesktop: false,
    })).toEqual({
      mode: 'list',
    })

    expect(resolveNodeSelection({
      nodes,
      queryNodeId: nodes[1]!.id,
      isDesktop: false,
    })).toEqual({
      mode: 'selected',
      node: nodes[1],
    })

    expect(resolveNodeSelection({
      nodes,
      queryNodeId: 'missing-node-id',
      isDesktop: true,
    })).toEqual({
      mode: 'missing',
      requestedId: 'missing-node-id',
    })

    expect(resolveNodeSelection({
      nodes,
      queryNodeId: 'missing-node-id',
      isDesktop: false,
    })).toEqual({
      mode: 'missing',
      requestedId: 'missing-node-id',
    })

    expect(resolveNodeSelection({
      nodes: [],
      queryNodeId: null,
      isDesktop: true,
    })).toEqual({
      mode: 'empty',
    })

    expect(resolveNodeSelection({
      nodes: [],
      queryNodeId: 'missing-when-empty',
      isDesktop: true,
    })).toEqual({
      mode: 'missing',
      requestedId: 'missing-when-empty',
    })

    // Pinned node survives viewport narrowing and list reordering without silently switching.
    expect(resolveNodeSelection({
      nodes: [nodes[1]!, nodes[0]!, nodes[2]!],
      queryNodeId: null,
      pinnedNodeId: nodes[0]!.id,
      isDesktop: false,
    })).toEqual({
      mode: 'selected',
      node: nodes[0],
    })

    // A previously pinned node that disappears from refreshed nodes must enter explicit removed state rather than silently switching to another node.
    expect(resolveNodeSelection({
      nodes: [nodes[1]!, nodes[2]!],
      queryNodeId: null,
      pinnedNodeId: nodes[0]!.id,
      isDesktop: true,
    })).toEqual({
      mode: 'removed',
      removedId: nodes[0]!.id,
    })
    expect(resolveNodeSelection({
      nodes: [nodes[1]!, nodes[2]!],
      queryNodeId: null,
      pinnedNodeId: nodes[0]!.id,
      isDesktop: false,
    })).toEqual({
      mode: 'removed',
      removedId: nodes[0]!.id,
    })
  })

  it('provides explicit target node names, concrete confirm verbs, and accurate revoke re-enrollment copy', () => {
    expect(NODE_DANGER_ACTION_ORDER).toEqual([
      'rotate',
      'revoke',
      'reset-traffic',
      'delete',
    ])
    for (const action of NODE_DANGER_ACTION_ORDER) {
      const meta = NODE_DANGER_ACTIONS[action]
      expect(meta.confirmLabel).not.toBe('确认执行')
      expect(meta.confirmLabel).toMatch(/^确认/)
      expect(meta.description('Alpha SG')).toContain('Alpha SG')
    }
    expect(NODE_DANGER_ACTIONS.revoke.description('Alpha SG')).toContain('独立新节点')
    expect(NODE_DANGER_ACTIONS.revoke.description('Alpha SG')).toContain('不会因重新注册恢复')
  })

  it('formats node traffic quota summaries from ManagedNode fields', () => {
    expect(formatNodeQuotaSummary(makeNode({
      traffic_limit_bytes: 0,
      traffic_reset_day: 1,
    }))).toBe('不限 · 每月 1 日 UTC 重置')
    expect(formatNodeQuotaSummary(makeNode({
      traffic_limit_bytes: 500 * 1024 ** 3,
      traffic_reset_day: 15,
    }))).toBe('500 GiB / 周期 · 每月 15 日 UTC 重置')
  })

  it('normalizes existing node regions, handles unassigned entries, and avoids sentinel collisions', () => {
    expect(resolveNodeRegion('SG')).toEqual({
      key: 'SG',
      code: 'SG',
      displayCode: 'SG',
      zhName: '新加坡',
      filterValue: 'region:SG',
    })
    expect(resolveNodeRegion(' sg ')).toEqual(resolveNodeRegion('SG'))
    expect(resolveNodeRegion('🇸🇬')).toEqual(resolveNodeRegion('SG'))
    expect(resolveNodeRegion('🇭🇰')).toMatchObject({
      key: 'HK',
      displayCode: 'HK',
      zhName: '香港',
      filterValue: 'region:HK',
    })
    expect(resolveNodeRegion('eu')).toEqual({
      key: 'EU',
      code: 'EU',
      displayCode: 'EU',
      zhName: '欧盟',
      filterValue: 'region:EU',
    })
    expect(resolveNodeRegion('🇪🇺')).toEqual(resolveNodeRegion('EU'))
    expect(resolveNodeRegion('zz')).toEqual({
      key: 'ZZ',
      code: 'ZZ',
      displayCode: 'ZZ',
      zhName: '',
      filterValue: 'region:ZZ',
    })
    expect(resolveNodeRegion('🇿🇿')).toEqual(resolveNodeRegion('ZZ'))
    expect(resolveNodeRegion('US-West')).toEqual({
      key: 'US-WEST',
      code: 'US-West',
      displayCode: 'US-West',
      zhName: '',
      filterValue: 'region:US-WEST',
    })
    expect(resolveNodeRegion('all').filterValue).toBe('region:ALL')
    expect(resolveNodeRegion('unassigned').filterValue).toBe('region:UNASSIGNED')
    // Object.prototype keys must be treated as custom regions without crashing lookup or option sorting.
    const protoKeys = [
      'toString',
      'constructor',
      'valueOf',
      '__proto__',
    ]
    for (const protoKey of protoKeys) {
      expect(resolveNodeRegion(protoKey)).toEqual({
        key: protoKey.toUpperCase(),
        code: protoKey,
        displayCode: protoKey,
        zhName: '',
        filterValue: `region:${protoKey.toUpperCase()}`,
      })
    }
    const protoNodes = [
      makeNode({ id: '40000001-0000-0000-0000-000000000000', name: 'Proto 1', region: 'toString' }),
      makeNode({ id: '40000002-0000-0000-0000-000000000000', name: 'Proto 2', region: 'constructor' }),
    ]
    expect(buildNodeRegionFilterOptions(protoNodes).map(option => option.value)).toEqual([
      NODE_REGION_FILTER_ALL,
      'region:CONSTRUCTOR',
      'region:TOSTRING',
    ])
    expect(filterManagedNodes(protoNodes, '', 'all', 'region:TOSTRING').map(node => node.name)).toEqual(['Proto 1'])
    expect(resolveNodeRegion('')).toEqual({
      key: null,
      code: '',
      displayCode: '无地区',
      zhName: '',
      filterValue: NODE_REGION_FILTER_UNASSIGNED,
    })
    expect(resolveNodeRegion('   ')).toEqual(resolveNodeRegion(''))
    expect(hasNodeRegion('SG')).toBe(true)
    expect(hasNodeRegion('   ')).toBe(false)
    expect(formatNodeRegionBadge('jp')).toBe('JP')
    expect(formatNodeRegionBadge('')).toBe('无地区')
  })

  it('builds deterministic region options with faceted counts, unassigned bucket, and stale active selection support', () => {
    const fleet: ManagedNode[] = [
      ...Array.from({ length: 6 }, (_, index) => makeNode({
        id: `300000${String(index + 1).padStart(2, '0')}-0000-0000-0000-000000000000`,
        name: `Fleet SG ${index + 1}`,
        region: index === 1
          ? 'sg'
          : index === 2
            ? '🇸🇬'
            : 'SG',
        hidden: index === 0,
      })),
      ...Array.from({ length: 5 }, (_, index) => makeNode({
        id: `300000${String(index + 7).padStart(2, '0')}-0000-0000-0000-000000000000`,
        name: `Fleet JP ${index + 1}`,
        region: 'JP',
        hidden: index === 0,
      })),
      ...Array.from({ length: 5 }, (_, index) => makeNode({
        id: `300000${String(index + 12).padStart(2, '0')}-0000-0000-0000-000000000000`,
        name: `Fleet HK ${index + 1}`,
        region: index === 0
          ? '🇭🇰'
          : 'HK',
      })),
      ...Array.from({ length: 5 }, (_, index) => makeNode({
        id: `300000${String(index + 17).padStart(2, '0')}-0000-0000-0000-000000000000`,
        name: `Fleet US ${index + 1}`,
        region: 'US',
        disabled: index === 0,
      })),
      ...Array.from({ length: 4 }, (_, index) => makeNode({
        id: `300000${String(index + 22).padStart(2, '0')}-0000-0000-0000-000000000000`,
        name: `Fleet DE ${index + 1}`,
        region: 'DE',
      })),
      ...Array.from({ length: 3 }, (_, index) => makeNode({
        id: `300000${String(index + 26).padStart(2, '0')}-0000-0000-0000-000000000000`,
        name: `Fleet EU ${index + 1}`,
        region: 'EU',
      })),
      makeNode({
        id: '30000029-0000-0000-0000-000000000000',
        name: 'Fleet Unassigned 1',
        region: '',
        hidden: true,
      }),
      makeNode({
        id: '30000030-0000-0000-0000-000000000000',
        name: 'Fleet Unassigned 2',
        region: '   ',
      }),
    ]

    expect(fleet).toHaveLength(30)

    const allOptions = buildNodeRegionFilterOptions(fleet)
    expect(allOptions.map(option => ({ value: option.value, label: option.label, count: option.count }))).toEqual([
      { value: NODE_REGION_FILTER_ALL, label: '全部地区', count: 30 },
      { value: 'region:DE', label: 'DE · 德国（4）', count: 4 },
      { value: 'region:EU', label: 'EU · 欧盟（3）', count: 3 },
      { value: 'region:HK', label: 'HK · 香港（5）', count: 5 },
      { value: 'region:JP', label: 'JP · 日本（5）', count: 5 },
      { value: 'region:SG', label: 'SG · 新加坡（6）', count: 6 },
      { value: 'region:US', label: 'US · 美国（5）', count: 5 },
      { value: NODE_REGION_FILTER_UNASSIGNED, label: '无地区（2）', count: 2 },
    ])

    // Faceted counts reflect active status/search while preserving selectable regions.
    const hiddenOptions = buildNodeRegionFilterOptions(fleet, '', 'hidden')
    expect(hiddenOptions.find(option => option.value === 'region:JP')?.label).toBe('JP · 日本（1）')
    expect(hiddenOptions.find(option => option.value === 'region:SG')?.label).toBe('SG · 新加坡（1）')
    expect(hiddenOptions.find(option => option.value === NODE_REGION_FILTER_UNASSIGNED)?.label).toBe('无地区（1）')
    expect(hiddenOptions.find(option => option.value === 'region:DE')?.label).toBe('DE · 德国（0）')

    // Combined region + status + search filters preserve original node order.
    expect(filterManagedNodes(fleet, '', 'all', 'region:SG').map(node => node.name)).toEqual([
      'Fleet SG 1',
      'Fleet SG 2',
      'Fleet SG 3',
      'Fleet SG 4',
      'Fleet SG 5',
      'Fleet SG 6',
    ])
    expect(filterManagedNodes(fleet, '', 'hidden', 'region:SG').map(node => node.name)).toEqual([
      'Fleet SG 1',
    ])
    expect(filterManagedNodes(fleet, '', 'all', NODE_REGION_FILTER_UNASSIGNED).map(node => node.name)).toEqual([
      'Fleet Unassigned 1',
      'Fleet Unassigned 2',
    ])
    expect(filterManagedNodes(fleet, '新加坡', 'all', 'all')).toHaveLength(6)
    expect(filterManagedNodes(fleet, '无', 'all', 'all')).toEqual([])
    expect(filterManagedNodes(fleet, 'Fleet JP', 'hidden', 'region:JP').map(node => node.name)).toEqual(['Fleet JP 1'])
    expect(filterManagedNodes(fleet, '', 'disabled', 'region:DE')).toEqual([])

    // Stale active region remains selectable with count 0 when its last node changes region or is removed.
    const withoutUnassigned = fleet.filter(node => hasNodeRegion(node.region))
    expect(buildNodeRegionFilterOptions(withoutUnassigned).some(option => option.value === NODE_REGION_FILTER_UNASSIGNED)).toBe(false)
    const staleOptions = buildNodeRegionFilterOptions(withoutUnassigned, '', 'all', 'region:TW')
    expect(staleOptions.find(option => option.value === 'region:TW')).toEqual({
      value: 'region:TW',
      label: 'TW · 台湾（0）',
      shortLabel: 'TW · 台湾',
      count: 0,
    })

    expect(formatActiveNodeFilterCriteria({
      query: '  relay  ',
      regionFilter: 'region:JP',
      statusFilter: 'hidden',
      regionOptions: allOptions,
    })).toEqual([
      '地区：JP · 日本',
      '状态：已隐藏',
      '搜索：“relay”',
    ])
    expect(formatActiveNodeFilterCriteria({
      query: '',
      regionFilter: NODE_REGION_FILTER_UNASSIGNED,
      statusFilter: 'all',
      regionOptions: allOptions,
    })).toEqual(['地区：无地区'])
    expect(formatActiveNodeFilterCriteria({
      query: '',
      regionFilter: NODE_REGION_FILTER_ALL,
      statusFilter: 'all',
      regionOptions: allOptions,
    })).toEqual([])
  })
})
