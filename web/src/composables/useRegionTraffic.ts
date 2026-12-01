import type { EChartsOption } from 'echarts/types/dist/shared'
import type { Ref } from 'vue'
import type { NodeData } from '@/stores/nodes'
import { computed, ref, shallowRef, watch } from 'vue'
import { useAppStore } from '@/stores/app'
import { getCoordByCode, getCountryCodeFromRegion } from '@/utils/geoHelper'
import { formatBytesPerSecondSplit } from '@/utils/helper'
import { getRegionDisplayName } from '@/utils/regionHelper'

interface RegionTraffic {
  code: string
  name: string
  coord: [number, number]
  online: number
  up: number
  down: number
  nodes: NodeData[]
}

const regionDisplayNames = typeof Intl.DisplayNames === 'function'
  ? new Intl.DisplayNames(['zh-Hans'], { type: 'region' })
  : null

function resolveCountryDisplayName(region: string, code: string): string {
  const regionName = getRegionDisplayName(region)
  if (regionName !== region)
    return regionName

  return regionDisplayNames?.of(code) ?? code
}

const callouts = {
  HK: ['香港', 'left'],
  TW: ['台湾', 'right'],
  JP: ['日本', 'top'],
  SG: ['新加坡', 'bottom'],
} as const

export function useRegionTraffic(nodes: Ref<NodeData[]>, mapName: Ref<string | undefined>) {
  const app = useAppStore()
  const shade = (light: string, dark: string) => (app.isDark ? dark : light)
  const bands = computed(() => [
    {
      min: 0,
      label: '0',
      color: shade('#b4c2c6', '#586772'),
    },
    {
      min: 1,
      label: '<32 KB/s',
      color: shade('#a6d6ca', '#355e63'),
    },
    {
      min: 32 * 1024,
      label: '32–256 KB/s',
      color: shade('#69b9a5', '#338980'),
    },
    {
      min: 256 * 1024,
      label: '256 KB/s–1 MB/s',
      color: shade('#318e7b', '#51b89d'),
    },
    {
      min: 1024 * 1024,
      label: '≥1 MB/s',
      color: shade('#136554', '#99e4be'),
    },
  ])

  const regions = computed(() => {
    const groups = new Map<string, RegionTraffic>()
    for (const node of nodes.value) {
      const code = getCountryCodeFromRegion(node.region)
      if (!code)
        continue
      let group = groups.get(code)
      if (!group) {
        const coord = getCoordByCode(code)
        if (!coord)
          continue
        group = {
          code,
          name: resolveCountryDisplayName(node.region, code),
          coord,
          online: 0,
          up: 0,
          down: 0,
          nodes: [],
        }
        groups.set(code, group)
      }
      group.nodes.push(node)
      if (node.online) {
        group.online++
        group.up += node.net_out || 0
        group.down += node.net_in || 0
      }
    }
    return groups
  })
  function rateFor(code: string) {
    return regions.value.get(code) ?? { up: 0, down: 0, nodes: [] }
  }
  function formatRate(bytes: number) {
    const { value, unit } = formatBytesPerSecondSplit(bytes, app.byteDecimals)
    return `${value} ${unit}`
  }

  const points = computed(() => Array.from(regions.value.values()).sort((a, b) =>
    b.online - a.online || b.nodes.length - a.nodes.length,
  ))
  const selected = ref('')
  const detail = computed(() => regions.value.get(selected.value))
  function selectRegion(code: string) {
    if (!regions.value.has(code))
      return
    selected.value = selected.value === code
      ? ''
      : code
  }
  watch(regions, (groups) => {
    if (selected.value && !groups.has(selected.value))
      selected.value = ''
  })
  const detailNodes = computed(() => [
    ...rateFor(selected.value).nodes,
  ].sort((a, b) =>
    Number(b.online) - Number(a.online) || (b.net_out + b.net_in) - (a.net_out + a.net_in)
    || a.uuid.localeCompare(b.uuid),
  ))

  const mapBands = computed(() => points.value.map(({ code, coord, up, down }) => {
    const rate = up + down
    const bandIndex = bands.value.reduce((index, band, i) => rate >= band.min
      ? i
      : index, 0)
    return { code, coord, bandIndex }
  }).sort((a, b) => a.code.localeCompare(b.code)))
  const mapBandSignature = computed(() => mapName.value
    ? mapBands.value.map(p => `${p.code}:${p.bandIndex}`).join('|')
    : '')
  const chartOption = shallowRef<EChartsOption>({})
  watch([
    mapName,
    () => app.isDark,
    mapBandSignature,
  ], () => {
    if (!mapName.value)
      return
    const data = mapBands.value.map(({ code, coord, bandIndex }) => {
      const { color } = bands.value[bandIndex]!
      return {
        name: code,
        value: bandIndex,
        coord: [coord[1], coord[0]] as [number, number],
        itemStyle: { areaColor: color, color },
        emphasis: {
          itemStyle: {
            areaColor: color,
            borderColor: shade('#245d50', '#d9f1e8'),
          },
        },
      }
    })
    chartOption.value = {
      animationDurationUpdate: 300,
      animationEasingUpdate: 'cubicOut',
      series: [
        {
          type: 'map',
          map: mapName.value,
          roam: false,
          selectedMode: false,
          left: 'center',
          top: 'middle',
          height: '90%',
          aspectScale: 1,
          emphasis: {
            label: { show: false },
            itemStyle: {
              areaColor: shade('#e3eaec', '#394755'),
              borderColor: shade('#73968d', '#a3c4c2'),
              borderWidth: 0.5,
            },
          },
          itemStyle: {
            areaColor: shade('#e3eaec', '#394755'),
            borderColor: shade('#bdcbd0', '#26313c'),
            borderWidth: 0.5,
          },
          data,
          markPoint: {
            symbol: 'circle',
            symbolSize: 5,
            label: { show: false },
            data: data.map((r) => {
              const callout = callouts[r.name as keyof typeof callouts]
              return {
                name: r.name,
                coord: r.coord,
                value: r.value,
                symbolSize: callout ? 7 : 5,
                itemStyle: {
                  color: r.itemStyle.color,
                  borderColor: shade('#ffffff', '#e0f4ec'),
                  borderWidth: 1,
                },
                label: callout
                  ? {
                      show: true,
                      formatter: callout[0],
                      position: callout[1],
                      distance: 3,
                      fontSize: 12,
                      fontWeight: 500,
                      color: shade('#23463e', '#f0f7f5'),
                      backgroundColor: shade('#f3faf7', '#14212a'),
                      padding: [4, 5] as [number, number],
                      borderRadius: 3,
                    }
                  : { show: false },
              }
            }),
          },
          label: { show: false },
        },
      ],
    }
  }, { immediate: true })

  return {
    points,
    bands,
    chartOption,
    selected,
    selectRegion,
    detail,
    detailNodes,
    rateFor,
    formatRate,
  }
}
