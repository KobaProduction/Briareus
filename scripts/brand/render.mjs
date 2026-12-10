import sharp from 'sharp';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';

let input = '';
for await (const chunk of process.stdin) input += chunk;
const { png: settings, jobs, base } = JSON.parse(input);
const { maxBytes, sizes, colors } = settings;
if (!Number.isInteger(maxBytes) || maxBytes < 1 || sizes?.length !== 1 || sizes[0] !== 256 || !colors?.length ||
    colors.some(n => !Number.isInteger(n) || n < 2 || n > 256)) {
  throw new Error('Invalid PNG settings: fixed size [256], positive maxBytes, colors 2..256 required');
}
const size = 256;
const colorCounts = [...new Set(colors)].sort((a, b) => b - a);
const copper = [232, 117, 22];
const dark = [10, 25, 40];
const delta = copper.map((c, i) => c - dark[i]);
const norm2 = delta.reduce((n, d) => n + d * d, 0);
const levelsToTry = [8, 6, 5, 4, 3];

function optimizeOuterFrame(raw, info, levels) {
  const out = Buffer.from(raw);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      if (x >= 45 && x <= 210 && y >= 45 && y <= 210) continue;
      const p = (y * size + x) * info.channels;
      let amount = delta.reduce((n, d, k) => n + d * (out[p + k] - dark[k]), 0) / norm2;
      amount = Math.max(0, Math.min(1, amount));
      const err2 = delta.reduce((n, d, k) => n + (out[p + k] - dark[k] - amount * d) ** 2, 0);
      if (err2 > 28 * 28) continue; // never recolor an unrelated service symbol
      const nearest = Math.round(amount * (levels - 1)) / (levels - 1);
      for (let k = 0; k < 3; k++) out[p + k] = Math.round(dark[k] + nearest * delta[k]);
    }
  }
  return out;
}

async function encodeBest(raw, info) {
  const encode = options => sharp(raw, { raw: info }).removeAlpha().png(options).toBuffer();
  const full = await encode({ palette: false, compressionLevel: 9, effort: 10 });
  if (full.length <= maxBytes) return { buffer: full, paletteColors: null, detail: 'lossless RGB' };
  for (const count of colorCounts) {
    const buffer = await encode({ palette: true, colours: count, dither: 0, compressionLevel: 9, effort: 10 });
    if (buffer.length <= maxBytes) return { buffer, paletteColors: count, detail: `${count}-color palette` };
  }
  return null;
}

const entries = [];
for (const job of jobs) {
  const source = await readFile(job.svg);
  const { data, info } = await sharp(source, { density: 96 }).resize(size, size, {
    fit: 'contain', background: { r: 0, g: 0, b: 0, alpha: 0 }
  }).flatten({ background: settings.background ?? '#0A1928' }).ensureAlpha().raw().toBuffer({ resolveWithObject: true });
  for (let i = 3; i < data.length; i += info.channels) {
    if (data[i] !== 255) throw new Error(`${job.svg}: icon background must be fully opaque`);
  }
  // Preserve the original artwork and the entire ornate frame. Re-quantize only the
  // outside copper/navy band when needed, leaving all service artwork untouched.
  let result = await encodeBest(data, info);
  if (!result || result.paletteColors !== null) {
    for (const levels of levelsToTry) {
      const improved = await encodeBest(optimizeOuterFrame(data, info, levels), info);
      if (improved && (improved.paletteColors === null || improved.paletteColors >= 32)) {
        result = improved;
        result.detail += `; ${levels}-level frame anti-alias`;
        break;
      }
    }
  }
  if (!result) throw new Error(`${job.svg}: cannot fit fixed 256px PNG into ${maxBytes} bytes without cutting artwork`);
  await writeFile(job.png, result.buffer);
  entries.push({ png: path.relative(base, job.png).replaceAll('\\', '/'),
    width: size, height: size, bytes: result.buffer.length, detail: result.detail });
  console.log(`${path.basename(job.png)}: ${size}x${size}, ${result.buffer.length} bytes, ${result.detail}`);
}
console.log(`Built ${entries.length} PNGs, each <= ${maxBytes} bytes.`);
