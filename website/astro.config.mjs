// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

const site = 'https://whizzzkid.github.io';
const base = '/scan-station';

export default defineConfig({
	site,
	base,
	integrations: [
		starlight({
			title: 'scan-station',
			description:
				'Headless document scanning server for Fujitsu ScanSnap & SANE USB scanners with parallel multi-backend uploads.',
			favicon: '/favicon.svg',
			logo: {
				light: './src/assets/logo-light.svg',
				dark: './src/assets/logo-dark.svg',
				replacesTitle: true,
			},
			lastUpdated: true,
			pagefind: true,
			editLink: {
				baseUrl: 'https://github.com/whizzzkid/scan-station/edit/main/website/',
			},
			social: [
				{
					icon: 'github',
					label: 'GitHub',
					href: 'https://github.com/whizzzkid/scan-station',
				},
			],
			expressiveCode: {
				themes: ['github-dark', 'github-light'],
				useStarlightDarkModeSwitch: true,
			},
			customCss: ['./src/styles/custom.css'],
			components: {
				PageFrame: './src/components/PageFrameOverride.astro',
			},
			head: [
				{
					tag: 'meta',
					attrs: {
						property: 'og:type',
						content: 'website',
					},
				},
				{
					tag: 'meta',
					attrs: {
						property: 'og:site_name',
						content: 'scan-station',
					},
				},
				{
					tag: 'meta',
					attrs: {
						property: 'og:image',
						content: `${site}${base}/og-image.svg`,
					},
				},
				{
					tag: 'meta',
					attrs: {
						name: 'twitter:card',
						content: 'summary_large_image',
					},
				},
				{
					tag: 'meta',
					attrs: {
						name: 'twitter:image',
						content: `${site}${base}/og-image.svg`,
					},
				},
				{
					tag: 'link',
					attrs: {
						rel: 'describedby',
						href: `${base}/llms.txt`,
					},
				},
			],
			sidebar: [
				{
					label: 'Getting Started',
					items: [
						{ label: 'Quick Start', slug: 'quick-start' },
						{ label: 'Upgrading from v1 to v2', slug: 'upgrading-v1-to-v2' },
					],
				},
				{
					label: 'Configuration & Backends',
					items: [
						{ label: 'Configuration Layers', slug: 'configuration-layers' },
						{ label: 'Environment Variables', slug: 'environment-variables' },
						{ label: 'Upload Backends', slug: 'backends' },
					],
				},
				{
					label: 'Hardware & CLI',
					items: [
						{ label: 'Hardware Compatibility', slug: 'hardware-compatibility' },
						{ label: 'CLI Reference', slug: 'cli-reference' },
					],
				},
				{
					label: 'Architecture & Contributing',
					items: [
						{ label: 'Architecture', slug: 'architecture' },
						{ label: 'Adding Backends', slug: 'adding-backends' },
					],
				},
			],
		}),
	],
});
