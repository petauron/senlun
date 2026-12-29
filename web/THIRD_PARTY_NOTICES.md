# Third-party notices for generated Web icons

`src/generated/icons.ts` contains only the icon glyphs referenced by Senlun. It
is generated from `@iconify/json`; the glyphs remain under their original
licenses. The root `LICENSE` contains the Apache License 2.0 text used by Senlun
and IconPark.

Licenses and notices for JavaScript packages actually included in the
production bundle are generated at build time by Vite at
`web/dist/THIRD_PARTY_LICENSES.md` and packaged in the Service release archive
as `web/THIRD_PARTY_LICENSES.md`.

## Apache ECharts 6.1.0

- Copyright 2017-2026 The Apache Software Foundation.
- Includes software developed at <https://www.apache.org/>.
- ECharts is Apache-2.0 licensed; the full text is included in the generated
  production-bundle license inventory.
- ECharts includes BSD-3-Clause D3-derived software by Mike Bostock; its full
  terms are in [`LICENSE.echarts-d3`](LICENSE.echarts-d3).

## IconPark Outline 1.4.2

- Copyright 2019-present ByteDance Inc.
- Source: <https://github.com/bytedance/IconPark>
- License: Apache-2.0.

## Lucide

- Copyright 2026 Lucide Icons and Contributors.
- Source: <https://github.com/lucide-icons/lucide>
- License: ISC. Some listed Lucide glyphs are derived from Feather and remain
  under the Feather MIT license.
- Full ISC and Feather MIT terms: [`LICENSE.lucide`](LICENSE.lucide).

## Tabler Icons 3.46.0

- Copyright 2020-2026 Paweł Kuna.
- Source: <https://github.com/tabler/tabler-icons>
- License: MIT.
- Full MIT terms: [`LICENSE.tabler`](LICENSE.tabler).

## Simple Icons 16.29.0

- Except Ubuntu and Debian, local operating-system SVG glyphs in `public/assets/logo/` are extracted from
  the existing `@iconify/json` Simple Icons collection, with brand colors applied.
- Source: <https://github.com/simple-icons/simple-icons>.
- License: CC0-1.0, <https://creativecommons.org/publicdomain/zero/1.0/>.
- Logos remain subject to their respective owners' trademark rights.

Ubuntu and Debian SVG assets and `public/maps/world.json` are the exact assets
served by the reference Emerald-Cazi theme. VisitorInfoCard, NodeEarthMaps,
and the world-map country mapping are adapted from that MIT-licensed theme
(Copyright 2026 Tokinx); see `LICENSE.emerald-cazi`. Brand rights remain with
the respective trademark owners.
