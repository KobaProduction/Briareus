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
const entries = [];
for (const job of jobs) {
  const source = await readFile(job.svg);
  const { data, info } = await sharp(source, { density: 96 }).resize(size, size, {
    fit: 'contain', background: { r: 0, g: 0, b: 0, alpha: 0 }
  }).ensureAlpha().raw().toBuffer({ resolveWithObject: true });
  for (let i = 3; i < data.length; i += info.channels) {
    if (data[i] !== 255) throw new Error(`${job.svg}: icon background must be fully opaque`);
  }
  const encode = options => sharp(data, { raw: info }).removeAlpha().png(options).toBuffer();
  let buffer = await encode({ palette: false, compressionLevel: 9, effort: 10 });
  let paletteColors = null;
  if (buffer.length > maxBytes) {
    buffer = null;
    for (const count of colorCounts) {
      const candidate = await encode({
        palette: true, colours: count, dither: 0, compressionLevel: 9, effort: 10
      });
      if (candidate.length <= maxBytes) {
        buffer = candidate;
        paletteColors = count;
        break;
      }
    }
  }
  if (!buffer) throw new Error(`${job.svg}: cannot fit fixed 256px PNG into ${maxBytes} bytes; simplify SVG artwork or palette`);
  await writeFile(job.png, buffer);
  entries.push({ svg: path.relative(base, job.svg).replaceAll('\\', '/'),
    png: path.relative(base, job.png).replaceAll('\\', '/'),
    width: size, height: size, bytes: buffer.length, paletteColors });
  console.log(`${path.basename(job.png)}: ${size}x${size}, ${buffer.length} bytes, ${paletteColors === null ? 'lossless RGB' : paletteColors + '-color palette'}`);
}
console.log(`Built ${entries.length} PNGs, each <= ${maxBytes} bytes.`);
