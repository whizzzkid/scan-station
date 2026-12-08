import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, '..');
const docsDir = path.join(rootDir, 'src', 'content', 'docs');
const outFile = path.join(rootDir, 'public', 'llms-full.txt');

const orderedPages = [
	'index.mdx',
	'quick-start.mdx',
	'upgrading-v1-to-v2.mdx',
	'configuration-layers.md',
	'environment-variables.md',
	'backends.mdx',
	'hardware-compatibility.md',
	'cli-reference.md',
	'architecture.md',
	'adding-backends.md',
];

const sections = [
	'# scan-station Documentation (Full)',
	'',
	'> Headless document scanning server in Rust for Fujitsu ScanSnap and SANE USB scanners.',
	'',
];

for (const file of orderedPages) {
	const fullPath = path.join(docsDir, file);
	if (!fs.existsSync(fullPath)) continue;
	const raw = fs.readFileSync(fullPath, 'utf8');
	const cleaned = raw
		.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n?/, '')
		.replace(/^import\s+.*?;?\r?\n/gm, '')
		.trim();
	sections.push(`<!-- source: ${file} -->`);
	sections.push('');
	sections.push(cleaned);
	sections.push('');
	sections.push('---');
	sections.push('');
}

fs.writeFileSync(outFile, sections.join('\n'), 'utf8');
console.log(`Generated ${path.relative(rootDir, outFile)} (${orderedPages.length} pages)`);
