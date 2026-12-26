// Makes crates/app/assets/file-icons.txt from an unpacked npm package "material-icon-theme".
// Usage: node scripts/file-icons.mjs <package folder>
import { readFileSync, writeFileSync } from 'node:fs';

const from = process.argv[2];
const theme = JSON.parse(readFileSync(`${from}/dist/material-icons.json`, 'utf8'));
// The theme lists every folder also as ".x", "_x", "-x" and "__x__"; the program knows these itself.
const bare = (n) => n.match(/^__(.+)__$/)?.[1] ?? n.replace(/^[._-]/, '');
const lower = (entries) => {
  const all = {};
  for (const [name, icon] of entries) if (!name.includes('/')) all[name.toLowerCase()] ??= icon;
  return all;
};
const tables = {
  name: lower(Object.entries(theme.fileNames)),
  ext: lower([...Object.entries(theme.fileExtensions), ...['service', 'timer', 'socket'].map((e) => [e, 'systemd'])]),
  folder: lower(Object.entries(theme.folderNames).map(([n, icon]) => [bare(n), icon])),
};
const used = new Set(Object.values(tables).flatMap(Object.values));
for (const icon of [...used]) if (theme.iconDefinitions[`${icon}_light`]) used.add(`${icon}_light`);
const lines = [...used].sort().map((icon) => {
  const file = theme.iconDefinitions[icon].iconPath.split('/').pop();
  const svg = readFileSync(`${from}/icons/${file}`, 'utf8').replace(/\s*[\r\n\t]+\s*/g, ' ').trim();
  // Drawn at this size, so that they stay sharp when shown small.
  const sized = svg.replace(/^<svg[^>]*>/, (head) => head.replace(/\s(width|height)="[^"]*"/g, '').replace('<svg', '<svg width="16" height="16"'));
  return `icon\t${icon}\t${sized}`;
});
for (const [kind, table] of Object.entries(tables)) for (const name of Object.keys(table).sort()) lines.push(`${kind}\t${name}\t${table[name]}`);
writeFileSync(new URL('../crates/app/assets/file-icons.txt', import.meta.url), lines.join('\n') + '\n');
