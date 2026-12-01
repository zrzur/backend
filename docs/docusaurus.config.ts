import { themes as prismThemes } from 'prism-react-renderer';
import type { Config } from '@docusaurus/types';
import type * as Preset from '@docusaurus/preset-classic';

/**
 * Local developer documentation site for the Zrzur backend tree.
 *
 * Publication status: NOT published. Do not treat `url` as a live public docs host.
 * OpenAPI Scalar plugin is disabled until a Zrzur-owned OpenAPI document is available
 * (do not fetch stoat.chat openapi.json at runtime).
 */
const config: Config = {
  title: 'Zrzur Developers',
  tagline: 'Developer documentation for Zrzur (derived from Stoat)',
  // Official square dark-app favicon; do not hotlink upstream.
  favicon: '/img/favicon.ico',

  future: {
    v4: true,
    // v4 turns on the Rspack bundler since 3.10; this unpublished site keeps webpack
    faster: false,
  },

  // Unpublished local site only — not a verified public docs hostname.
  url: 'http://127.0.0.1:3000',
  baseUrl: '/',

  organizationName: 'zrzur',
  projectName: 'backend',

  onBrokenLinks: 'throw',

  i18n: {
    defaultLocale: 'en',
    locales: ['en'],
  },

  presets: [
    [
      'classic',
      {
        docs: {
          routeBasePath: '/',
          sidebarPath: './sidebars.ts',
          // Planned public edit URL when zrzur/backend is published (pending).
          editUrl: undefined,
        },
      } satisfies Preset.Options,
    ],
  ],

  plugins: [
    [
      '@docusaurus/plugin-client-redirects',
      {
        fromExtensions: ['html', 'htm'],
        redirects: [
          {
            from: '/developers/api/reference.html',
            to: '/developers/endpoints',
          },
          {
            from: '/contrib.html',
            to: '/developing/contrib',
          },
          {
            from: '/contrib',
            to: '/developing/contrib',
          },
        ],
      },
    ],
  ],

  themeConfig: {
    colorMode: {
      respectPrefersColorScheme: true,
    },
    navbar: {
      logo: {
        alt: 'Zrzur for Developers',
        src: '/img/navbar.light.svg',
        srcDark: '/img/navbar.dark.svg',
      },
      items: [
        {
          type: 'doc',
          docId: 'index',
          label: 'Docs',
        },
        {
          href: 'https://github.com/zrzur',
          label: 'GitHub',
          position: 'right',
        },
      ],
    },
    footer: {
      style: 'dark',
      links: [
        {
          title: 'Developers',
          items: [
            {
              label: 'Source (planned org)',
              href: 'https://github.com/zrzur',
            },
            {
              label: 'Upstream Stoat (attribution)',
              href: 'https://github.com/stoatchat/stoatchat',
            },
          ],
        },
        {
          title: 'Product',
          items: [
            {
              label: 'zrzur.com',
              href: 'https://zrzur.com',
            },
          ],
        },
      ],
      copyright: `Zrzur documentation (local). Upstream Stoat/Revolt AGPL copyrights preserved in repository LICENSE files. © ${new Date().getFullYear()}`,
    },
    prism: {
      theme: prismThemes.github,
      darkTheme: prismThemes.dracula,
    },
  } satisfies Preset.ThemeConfig,
};

export default config;
