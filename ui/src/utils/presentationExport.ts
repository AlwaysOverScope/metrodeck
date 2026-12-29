/**
 * Zero-dependency exporters for MetroDeck Presentations (`.deck.json`):
 * - `.pptx` (OpenXML PresentationML ZIP archive — opens natively in PowerPoint, Keynote, Google Slides)
 * - `.pdf`  (Multi-page 16:9 widescreen PDF)
 * - `.html` (Self-contained standalone offline HTML deck with keyboard presenter controls)
 */

import { saveExportedBytes, type SaveExportResult } from '../services/fileExport.ts';
import {
  buildHtmlSlideSrcdoc,
  escapeHtml,
  getThemeTokens,
  sanitizeSlideBackground,
  sanitizeSlideColor,
  stripHtmlToPlainText,
  type PresentationDeck,
  type PresentationSlide,
  type PresentationThemeTokens,
} from './presentationDeck.ts';

export type DeckExportResult = SaveExportResult;

function sanitizeFilenameBase(raw: string): string {
  const clean = (raw || 'Presentation')
    .replace(/\.deck\.json$/i, '')
    .replace(/[<>:"/\\|?*\x00-\x1f]/g, '_')
    .trim();
  return clean || 'Presentation';
}

// ============================================================================
// 1. Pure-TS ZIP (Store + CRC32) for OOXML `.pptx`
// ============================================================================

const CRC32_TABLE = (() => {
  const tbl = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let j = 0; j < 8; j++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    tbl[i] = c >>> 0;
  }
  return tbl;
})();

function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) {
    c = CRC32_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function buildZipArchive(files: Array<{ name: string; data: Uint8Array }>): Uint8Array {
  const enc = new TextEncoder();
  const localParts: Uint8Array[] = [];
  const centralParts: Uint8Array[] = [];
  let offset = 0;

  for (const file of files) {
    const nameBytes = enc.encode(file.name);
    const checksum = crc32(file.data);
    const size = file.data.length;

    const localHeader = new Uint8Array(30 + nameBytes.length);
    const lv = new DataView(localHeader.buffer);
    lv.setUint32(0, 0x04034b50, true); // Local file header signature
    lv.setUint16(4, 20, true); // Version needed to extract (2.0)
    lv.setUint16(6, 0x0800, true); // UTF-8 filename flag
    lv.setUint16(8, 0, true); // Compression: store
    lv.setUint16(10, 0, true); // Mod time
    lv.setUint16(12, 0x5421, true); // Mod date
    lv.setUint32(14, checksum, true);
    lv.setUint32(18, size, true);
    lv.setUint32(22, size, true);
    lv.setUint16(26, nameBytes.length, true);
    lv.setUint16(28, 0, true);
    localHeader.set(nameBytes, 30);

    localParts.push(localHeader, file.data);

    const centralHeader = new Uint8Array(46 + nameBytes.length);
    const cv = new DataView(centralHeader.buffer);
    cv.setUint32(0, 0x02014b50, true); // Central directory signature
    cv.setUint16(4, 20, true); // Version made by
    cv.setUint16(6, 20, true); // Version needed
    cv.setUint16(8, 0x0800, true); // UTF-8
    cv.setUint16(10, 0, true); // Store
    cv.setUint16(12, 0, true);
    cv.setUint16(14, 0x5421, true);
    cv.setUint32(16, checksum, true);
    cv.setUint32(20, size, true);
    cv.setUint32(24, size, true);
    cv.setUint16(28, nameBytes.length, true);
    cv.setUint16(30, 0, true);
    cv.setUint16(32, 0, true);
    cv.setUint16(34, 0, true);
    cv.setUint16(36, 0, true);
    cv.setUint32(38, 0, true);
    cv.setUint32(42, offset, true);
    centralHeader.set(nameBytes, 46);

    centralParts.push(centralHeader);
    offset += localHeader.length + size;
  }

  const centralSize = centralParts.reduce((acc, p) => acc + p.length, 0);
  const eocd = new Uint8Array(22);
  const ev = new DataView(eocd.buffer);
  ev.setUint32(0, 0x06054b50, true);
  ev.setUint16(4, 0, true);
  ev.setUint16(6, 0, true);
  ev.setUint16(8, files.length, true);
  ev.setUint16(10, files.length, true);
  ev.setUint32(12, centralSize, true);
  ev.setUint32(16, offset, true);
  ev.setUint16(20, 0, true);

  const totalLen = offset + centralSize + eocd.length;
  const out = new Uint8Array(totalLen);
  let cursor = 0;
  for (const part of [...localParts, ...centralParts, eocd]) {
    out.set(part, cursor);
    cursor += part.length;
  }
  return out;
}

// ============================================================================
// 2. OpenXML PresentationML `.pptx` Builder
// ============================================================================

function xmlEsc(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&apos;');
}

function hex6(color: string, fallback = '0F172A'): string {
  const m = (color || '').trim().match(/^#?([0-9a-fA-F]{6})$/);
  return m ? m[1].toUpperCase() : fallback;
}

/** Convert pixels in 1280×720 space into PowerPoint 16:9 widescreen EMU (12192000 × 6858000). */
function pxToEmu(px: number): number {
  return Math.round(px * 9525);
}

interface TextParagraphSpec {
  text: string;
  sizePt: number;
  bold?: boolean;
  italic?: boolean;
  colorHex: string;
  bullet?: boolean;
  align?: 'l' | 'ctr' | 'r';
  font?: string;
  spaceAfterPt?: number;
}

function pptxTextBoxXml(opts: {
  id: number;
  name: string;
  x: number;
  y: number;
  w: number;
  h: number;
  fillHex?: string;
  borderHex?: string;
  paragraphs: TextParagraphSpec[];
  valign?: 't' | 'ctr' | 'b';
}): string {
  const fillXml = opts.fillHex
    ? `<a:solidFill><a:srgbClr val="${opts.fillHex}"/></a:solidFill>`
    : '<a:noFill/>';
  const lineXml = opts.borderHex
    ? `<a:ln w="12700"><a:solidFill><a:srgbClr val="${opts.borderHex}"/></a:solidFill></a:ln>`
    : '<a:ln><a:noFill/></a:ln>';

  const paras = opts.paragraphs
    .map((p) => {
      const algn = p.align ?? 'l';
      const sz = Math.round(p.sizePt * 100);
      const spcAft = p.spaceAfterPt ? `<a:spcAft><a:spcPts val="${Math.round(p.spaceAfterPt * 100)}"/></a:spcAft>` : '';
      const bu = p.bullet ? '<a:buChar char="•"/>' : '<a:buNone/>';
      const marL = p.bullet ? ' marL="285750" indent="-228600"' : '';
      const font = p.font ? `<a:latin typeface="${xmlEsc(p.font)}"/>` : '<a:latin typeface="Calibri"/>';
      return `<a:p><a:pPr algn="${algn}"${marL}>${spcAft}${bu}</a:pPr><a:r><a:rPr lang="en-US" sz="${sz}"${
        p.bold ? ' b="1"' : ''
      }${p.italic ? ' i="1"' : ''} dirty="0"><a:solidFill><a:srgbClr val="${
        p.colorHex
      }"/></a:solidFill>${font}</a:rPr><a:t>${xmlEsc(p.text)}</a:t></a:r></a:p>`;
    })
    .join('');

  return `<p:sp>
  <p:nvSpPr><p:cNvPr id="${opts.id}" name="${xmlEsc(opts.name)}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr>
  <p:spPr>
    <a:xfrm><a:off x="${pxToEmu(opts.x)}" y="${pxToEmu(opts.y)}"/><a:ext cx="${pxToEmu(opts.w)}" cy="${pxToEmu(opts.h)}"/></a:xfrm>
    <a:prstGeom prst="${opts.fillHex ? 'roundRect' : 'rect'}"><a:avLst/></a:prstGeom>
    ${fillXml}
    ${lineXml}
  </p:spPr>
  <p:txBody>
    <a:bodyPr wrap="square" lIns="114300" tIns="91440" rIns="114300" bIns="91440" anchor="${opts.valign ?? 't'}"/>
    <a:lstStyle/>
    ${paras || '<a:p><a:endParaRPr lang="en-US"/></a:p>'}
  </p:txBody>
</p:sp>`;
}

function buildPptxSlideXml(slide: PresentationSlide, theme: PresentationThemeTokens, slideNum: number, totalSlides: number): string {
  const bgHex = hex6(slide.background ?? theme.bg, hex6(theme.bg));
  const surfaceHex = hex6(theme.surface);
  const borderHex = hex6(theme.border);
  const textHex = hex6(theme.text);
  const mutedHex = hex6(theme.muted);
  const accentHex = hex6(slide.accent ?? theme.accent, hex6(theme.accent));
  const codeBgHex = hex6(theme.codeBg, '0F172A');

  const shapes: string[] = [];
  let sid = 2;

  // Top accent strip
  shapes.push(
    pptxTextBoxXml({
      id: sid++,
      name: 'AccentBar',
      x: 0,
      y: 0,
      w: 1280,
      h: 6,
      fillHex: accentHex,
      paragraphs: [],
    })
  );

  if (slide.kind === 'html' || slide.layout === 'html') {
    const lines = stripHtmlToPlainText(slide.html);
    shapes.push(
      pptxTextBoxXml({
        id: sid++,
        name: 'HtmlTitle',
        x: 72,
        y: 54,
        w: 1136,
        h: 90,
        paragraphs: [
          { text: 'CUSTOM HTML SLIDE', sizePt: 11, bold: true, colorHex: accentHex, spaceAfterPt: 6 },
          { text: slide.title || 'HTML Slide', sizePt: 34, bold: true, colorHex: textHex },
        ],
      })
    );
    const bodyParas: TextParagraphSpec[] = (lines.length > 0 ? lines.slice(0, 14) : ['(Custom HTML visual slide — export HTML or present in MetroDeck for full interactive rendering)']).map(
      (line) => ({ text: line, sizePt: 16, colorHex: mutedHex, spaceAfterPt: 6 })
    );
    shapes.push(
      pptxTextBoxXml({
        id: sid++,
        name: 'HtmlContent',
        x: 72,
        y: 164,
        w: 1136,
        h: 470,
        fillHex: surfaceHex,
        borderHex,
        paragraphs: bodyParas,
      })
    );
  } else if (slide.layout === 'title' || slide.layout === 'section') {
    const paras: TextParagraphSpec[] = [];
    if (slide.kicker) {
      paras.push({ text: slide.kicker.toUpperCase(), sizePt: 13, bold: true, colorHex: accentHex, spaceAfterPt: 14 });
    }
    paras.push({ text: slide.title, sizePt: 46, bold: true, colorHex: textHex, spaceAfterPt: 16 });
    if (slide.subtitle) {
      paras.push({ text: slide.subtitle, sizePt: 21, colorHex: mutedHex });
    }
    shapes.push(
      pptxTextBoxXml({
        id: sid++,
        name: 'Cover',
        x: 84,
        y: 170,
        w: 1112,
        h: 360,
        valign: 'ctr',
        paragraphs: paras,
      })
    );
  } else if (slide.layout === 'quote') {
    const paras: TextParagraphSpec[] = [
      {
        text: `“${slide.quote || slide.body || slide.title}”`,
        sizePt: 34,
        italic: true,
        colorHex: textHex,
        align: 'ctr',
        spaceAfterPt: 20,
      },
    ];
    if (slide.quoteAuthor) {
      paras.push({ text: `— ${slide.quoteAuthor}`, sizePt: 18, bold: true, colorHex: accentHex, align: 'ctr' });
    }
    shapes.push(
      pptxTextBoxXml({
        id: sid++,
        name: 'Quote',
        x: 120,
        y: 170,
        w: 1040,
        h: 360,
        valign: 'ctr',
        paragraphs: paras,
      })
    );
  } else {
    // Standard header
    const headParas: TextParagraphSpec[] = [];
    if (slide.kicker) {
      headParas.push({ text: slide.kicker.toUpperCase(), sizePt: 11, bold: true, colorHex: accentHex, spaceAfterPt: 4 });
    }
    headParas.push({ text: slide.title, sizePt: 32, bold: true, colorHex: textHex, spaceAfterPt: 4 });
    if (slide.subtitle) {
      headParas.push({ text: slide.subtitle, sizePt: 15, colorHex: mutedHex });
    }
    shapes.push(
      pptxTextBoxXml({
        id: sid++,
        name: 'Header',
        x: 72,
        y: 44,
        w: 1136,
        h: 125,
        paragraphs: headParas,
      })
    );

    if (slide.layout === 'two_column') {
      const leftParas: TextParagraphSpec[] = [];
      if (slide.leftTitle) {
        leftParas.push({ text: slide.leftTitle, sizePt: 20, bold: true, colorHex: accentHex, spaceAfterPt: 10 });
      }
      for (const b of slide.leftBullets ?? []) {
        leftParas.push({ text: b, sizePt: 16, colorHex: textHex, bullet: true, spaceAfterPt: 8 });
      }
      const rightParas: TextParagraphSpec[] = [];
      if (slide.rightTitle) {
        rightParas.push({ text: slide.rightTitle, sizePt: 20, bold: true, colorHex: accentHex, spaceAfterPt: 10 });
      }
      for (const b of slide.rightBullets ?? []) {
        rightParas.push({ text: b, sizePt: 16, colorHex: textHex, bullet: true, spaceAfterPt: 8 });
      }
      shapes.push(
        pptxTextBoxXml({
          id: sid++,
          name: 'LeftColumn',
          x: 72,
          y: 184,
          w: 548,
          h: 456,
          fillHex: surfaceHex,
          borderHex,
          paragraphs: leftParas,
        }),
        pptxTextBoxXml({
          id: sid++,
          name: 'RightColumn',
          x: 660,
          y: 184,
          w: 548,
          h: 456,
          fillHex: surfaceHex,
          borderHex,
          paragraphs: rightParas,
        })
      );
    } else if (slide.layout === 'metrics') {
      const metrics = slide.metrics ?? [];
      const count = Math.max(1, Math.min(4, metrics.length));
      const gap = 24;
      const cardW = Math.floor((1136 - gap * (count - 1)) / count);
      metrics.slice(0, 4).forEach((m, i) => {
        const paras: TextParagraphSpec[] = [
          { text: m.value, sizePt: 40, bold: true, colorHex: accentHex, spaceAfterPt: 8 },
          { text: m.label, sizePt: 18, bold: true, colorHex: textHex, spaceAfterPt: 6 },
        ];
        if (m.detail) {
          paras.push({ text: m.detail, sizePt: 13, colorHex: mutedHex });
        }
        shapes.push(
          pptxTextBoxXml({
            id: sid++,
            name: `Metric${i + 1}`,
            x: 72 + i * (cardW + gap),
            y: 220,
            w: cardW,
            h: 280,
            fillHex: surfaceHex,
            borderHex,
            valign: 'ctr',
            paragraphs: paras,
          })
        );
      });
    } else if (slide.layout === 'code') {
      const codeLines = (slide.code ?? '').split('\n').slice(0, 18);
      shapes.push(
        pptxTextBoxXml({
          id: sid++,
          name: 'CodeBlock',
          x: 72,
          y: 182,
          w: 1136,
          h: 310,
          fillHex: codeBgHex,
          borderHex,
          paragraphs: codeLines.map((line) => ({
            text: line || ' ',
            sizePt: 13,
            colorHex: 'E2E8F0',
            font: 'Consolas',
            spaceAfterPt: 2,
          })),
        })
      );
      if (slide.bullets && slide.bullets.length > 0) {
        shapes.push(
          pptxTextBoxXml({
            id: sid++,
            name: 'CodeNotes',
            x: 72,
            y: 512,
            w: 1136,
            h: 136,
            paragraphs: slide.bullets.map((b) => ({
              text: b,
              sizePt: 15,
              colorHex: textHex,
              bullet: true,
              spaceAfterPt: 6,
            })),
          })
        );
      }
    } else if (slide.layout === 'blank') {
      const bodyLines = (slide.body ?? '').split('\n');
      shapes.push(
        pptxTextBoxXml({
          id: sid++,
          name: 'FreeformBody',
          x: 72,
          y: 184,
          w: 1136,
          h: 456,
          paragraphs: bodyLines.map((line) => ({
            text: line || ' ',
            sizePt: 18,
            colorHex: textHex,
            spaceAfterPt: 8,
          })),
        })
      );
    } else {
      // Bullets
      const bullets = slide.bullets ?? [];
      shapes.push(
        pptxTextBoxXml({
          id: sid++,
          name: 'BulletList',
          x: 72,
          y: 184,
          w: 1136,
          h: 456,
          paragraphs: bullets.map((b) => ({
            text: b,
            sizePt: 20,
            colorHex: textHex,
            bullet: true,
            spaceAfterPt: 12,
          })),
        })
      );
    }
  }

  // Footer slide number
  shapes.push(
    pptxTextBoxXml({
      id: sid++,
      name: 'SlideNumber',
      x: 1080,
      y: 668,
      w: 140,
      h: 34,
      paragraphs: [
        { text: `${slideNum} / ${totalSlides}`, sizePt: 10, colorHex: mutedHex, align: 'r' },
      ],
    })
  );

  return `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:bg><p:bgPr><a:solidFill><a:srgbClr val="${bgHex}"/></a:solidFill><a:effectLst/></p:bgPr></p:bg>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>
      ${shapes.join('\n      ')}
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>`;
}

function buildPptxNotesSlideXml(notesText: string): string {
  const paras = notesText
    .split('\n')
    .map((line) => `<a:p><a:r><a:rPr lang="en-US" sz="1200"/><a:t>${xmlEsc(line)}</a:t></a:r></a:p>`)
    .join('');
  return `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr/>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="2" name="Notes"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr>
        <p:spPr/>
        <p:txBody><a:bodyPr/><a:lstStyle/>${paras}</p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
</p:notes>`;
}

export function buildPresentationPptxBytes(deck: PresentationDeck): Uint8Array {
  const enc = new TextEncoder();
  const theme = getThemeTokens(deck.theme);
  const slides = deck.slides.length > 0 ? deck.slides : [];
  const files: Array<{ name: string; data: Uint8Array }> = [];
  const addText = (name: string, xml: string) => files.push({ name, data: enc.encode(xml) });

  const slideOverrides: string[] = [];
  const presSlideRels: string[] = [];
  const presSlideIds: string[] = [];

  slides.forEach((slide, idx) => {
    const n = idx + 1;
    const hasNotes = Boolean(slide.notes && slide.notes.trim().length > 0);
    slideOverrides.push(
      `  <Override PartName="/ppt/slides/slide${n}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>`
    );
    presSlideRels.push(
      `  <Relationship Id="rId${n + 1}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide${n}.xml"/>`
    );
    presSlideIds.push(`    <p:sldId id="${256 + idx}" r:id="rId${n + 1}"/>`);

    addText(`ppt/slides/slide${n}.xml`, buildPptxSlideXml(slide, theme, n, slides.length));

    const slideRelParts = [
      `  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>`,
    ];
    if (hasNotes) {
      slideOverrides.push(
        `  <Override PartName="/ppt/notesSlides/notesSlide${n}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml"/>`
      );
      slideRelParts.push(
        `  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide${n}.xml"/>`
      );
      addText(`ppt/notesSlides/notesSlide${n}.xml`, buildPptxNotesSlideXml(slide.notes!.trim()));
      addText(
        `ppt/notesSlides/_rels/notesSlide${n}.xml.rels`,
        `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="../slides/slide${n}.xml"/>
</Relationships>`
      );
    }
    addText(
      `ppt/slides/_rels/slide${n}.xml.rels`,
      `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
${slideRelParts.join('\n')}
</Relationships>`
    );
  });

  addText(
    '[Content_Types].xml',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/>
  <Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>
  <Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>
${slideOverrides.join('\n')}
</Types>`
  );

  addText(
    '_rels/.rels',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>`
  );

  addText(
    'ppt/presentation.xml',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" saveSubsetFonts="1">
  <p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>
  <p:sldIdLst>
${presSlideIds.join('\n')}
  </p:sldIdLst>
  <p:sldSz cx="12192000" cy="6858000"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>`
  );

  addText(
    'ppt/_rels/presentation.xml.rels',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
${presSlideRels.join('\n')}
</Relationships>`
  );

  addText(
    'ppt/slideMasters/slideMaster1.xml',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr/>
    </p:spTree>
  </p:cSld>
  <p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
  <p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>
</p:sldMaster>`
  );

  addText(
    'ppt/slideMasters/_rels/slideMaster1.xml.rels',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/>
</Relationships>`
  );

  addText(
    'ppt/slideLayouts/slideLayout1.xml',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank" preserve="1">
  <p:cSld name="Blank"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sldLayout>`
  );

  addText(
    'ppt/slideLayouts/_rels/slideLayout1.xml.rels',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/>
</Relationships>`
  );

  addText(
    'ppt/theme/theme1.xml',
    `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="MetroDeck">
  <a:themeElements>
    <a:clrScheme name="MetroDeck">
      <a:dk1><a:srgbClr val="${hex6(theme.text)}"/></a:dk1>
      <a:lt1><a:srgbClr val="${hex6(theme.bg)}"/></a:lt1>
      <a:dk2><a:srgbClr val="${hex6(theme.muted)}"/></a:dk2>
      <a:lt2><a:srgbClr val="${hex6(theme.surface)}"/></a:lt2>
      <a:accent1><a:srgbClr val="${hex6(theme.accent)}"/></a:accent1>
      <a:accent2><a:srgbClr val="38BDF8"/></a:accent2>
      <a:accent3><a:srgbClr val="10B981"/></a:accent3>
      <a:accent4><a:srgbClr val="F59E0B"/></a:accent4>
      <a:accent5><a:srgbClr val="F43F5E"/></a:accent5>
      <a:accent6><a:srgbClr val="A78BFA"/></a:accent6>
      <a:hlink><a:srgbClr val="${hex6(theme.accent)}"/></a:hlink>
      <a:folHlink><a:srgbClr val="${hex6(theme.muted)}"/></a:folHlink>
    </a:clrScheme>
    <a:fontScheme name="MetroDeck">
      <a:majorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>
      <a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont>
    </a:fontScheme>
    <a:fmtScheme name="MetroDeck">
      <a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst>
      <a:lnStyleLst><a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="19050"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="28575"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst>
      <a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst>
      <a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst>
    </a:fmtScheme>
  </a:themeElements>
</a:theme>`
  );

  return buildZipArchive(files);
}

export async function exportPresentationToPptx(
  deck: PresentationDeck,
  opts?: { filename?: string }
): Promise<DeckExportResult> {
  const bytes = buildPresentationPptxBytes(deck);
  const base = sanitizeFilenameBase(opts?.filename || deck.title);
  return saveExportedBytes(bytes, {
    filename: base.toLowerCase().endsWith('.pptx') ? base : `${base}.pptx`,
    mimeType: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
    description: 'PowerPoint Presentation (.pptx)',
    extension: 'pptx',
  });
}

// ============================================================================
// 3. Multi-Page 16:9 Landscape PDF Builder (960 × 540 pt)
// ============================================================================

function hexToRgb01(hex: string): [number, number, number] {
  const h = hex6(hex, '0F172A');
  const r = parseInt(h.slice(0, 2), 16) / 255;
  const g = parseInt(h.slice(2, 4), 16) / 255;
  const b = parseInt(h.slice(4, 6), 16) / 255;
  return [Number(r.toFixed(4)), Number(g.toFixed(4)), Number(b.toFixed(4))];
}

function pdfEscape(raw: string): string {
  const ascii = raw
    .replace(/[\u2018\u2019]/g, "'")
    .replace(/[\u201C\u201D]/g, '"')
    .replace(/\u2014/g, '--')
    .replace(/\u2013/g, '-')
    .replace(/\u2022/g, '*')
    .replace(/[^\x20-\x7E]/g, ' ');
  return ascii.replace(/\\/g, '\\\\').replace(/\(/g, '\\(').replace(/\)/g, '\\)');
}

function wrapText(text: string, maxChars: number): string[] {
  const out: string[] = [];
  for (const para of text.split('\n')) {
    const words = para.trim().split(/\s+/).filter(Boolean);
    if (words.length === 0) {
      out.push('');
      continue;
    }
    let line = words[0];
    for (let i = 1; i < words.length; i++) {
      if (line.length + 1 + words[i].length <= maxChars) {
        line += ` ${words[i]}`;
      } else {
        out.push(line);
        line = words[i];
      }
    }
    out.push(line);
  }
  return out;
}

function buildPdfSlideStream(slide: PresentationSlide, theme: PresentationThemeTokens, idx: number, total: number): string {
  const W = 960;
  const H = 540;
  const [br, bg, bb] = hexToRgb01(slide.background ?? theme.bg);
  const [sr, sg, sb] = hexToRgb01(theme.surface);
  const [tr, tg, tb] = hexToRgb01(theme.text);
  const [mr, mg, mb] = hexToRgb01(theme.muted);
  const [ar, ag, ab] = hexToRgb01(slide.accent ?? theme.accent);
  const [bdr, bdg, bdb] = hexToRgb01(theme.border);

  const ops: string[] = [];
  // Slide background + top accent bar
  ops.push(`${br} ${bg} ${bb} rg 0 0 ${W} ${H} re f`);
  ops.push(`${ar} ${ag} ${ab} rg 0 ${H - 5} ${W} 5 re f`);

  const drawText = (
    text: string,
    x: number,
    yTop: number,
    size: number,
    rgb: [number, number, number],
    font: 'F1' | 'F2' | 'F3' = 'F1'
  ) => {
    const yPdf = H - yTop - size;
    if (yPdf < 20) return;
    ops.push(
      `BT /${font} ${size} Tf ${rgb[0]} ${rgb[1]} ${rgb[2]} rg 1 0 0 1 ${x.toFixed(1)} ${yPdf.toFixed(
        1
      )} Tm (${pdfEscape(text)}) Tj ET`
    );
  };

  const drawBox = (x: number, yTop: number, w: number, h: number, fill: [number, number, number]) => {
    const yPdf = H - yTop - h;
    ops.push(`${fill[0]} ${fill[1]} ${fill[2]} rg ${x} ${yPdf} ${w} ${h} re f`);
    ops.push(`0.8 w ${bdr} ${bdg} ${bdb} RG ${x} ${yPdf} ${w} ${h} re S`);
  };

  if (slide.layout === 'title' || slide.layout === 'section') {
    let y = 175;
    if (slide.kicker) {
      drawText(slide.kicker.toUpperCase(), 64, y, 11, [ar, ag, ab], 'F2');
      y += 24;
    }
    for (const line of wrapText(slide.title, 36).slice(0, 3)) {
      drawText(line, 64, y, 36, [tr, tg, tb], 'F2');
      y += 44;
    }
    if (slide.subtitle) {
      y += 8;
      for (const line of wrapText(slide.subtitle, 68).slice(0, 3)) {
        drawText(line, 64, y, 16, [mr, mg, mb], 'F1');
        y += 24;
      }
    }
  } else if (slide.layout === 'quote') {
    let y = 185;
    for (const line of wrapText(`"${slide.quote || slide.body || slide.title}"`, 44).slice(0, 4)) {
      drawText(line, 90, y, 26, [tr, tg, tb], 'F2');
      y += 36;
    }
    if (slide.quoteAuthor) {
      drawText(`-- ${slide.quoteAuthor}`, 90, y + 14, 15, [ar, ag, ab], 'F2');
    }
  } else {
    let y = 40;
    const kicker = slide.kind === 'html' ? 'CUSTOM HTML SLIDE' : slide.kicker;
    if (kicker) {
      drawText(kicker.toUpperCase(), 56, y, 10, [ar, ag, ab], 'F2');
      y += 18;
    }
    drawText(slide.title.slice(0, 62), 56, y, 26, [tr, tg, tb], 'F2');
    y += 34;
    if (slide.subtitle) {
      drawText(slide.subtitle.slice(0, 96), 56, y, 13, [mr, mg, mb], 'F1');
      y += 22;
    }
    y += 14;

    if (slide.kind === 'html' || slide.layout === 'html') {
      drawBox(56, y, 848, 350, [sr, sg, sb]);
      const lines = stripHtmlToPlainText(slide.html);
      let cy = y + 20;
      for (const rawLine of (lines.length ? lines : ['Custom HTML Slide']).slice(0, 14)) {
        for (const l of wrapText(rawLine, 84).slice(0, 2)) {
          drawText(l, 74, cy, 13, [tr, tg, tb], 'F1');
          cy += 20;
        }
      }
    } else if (slide.layout === 'two_column') {
      drawBox(56, y, 410, 340, [sr, sg, sb]);
      drawBox(494, y, 410, 340, [sr, sg, sb]);
      let ly = y + 20;
      if (slide.leftTitle) {
        drawText(slide.leftTitle, 74, ly, 16, [ar, ag, ab], 'F2');
        ly += 28;
      }
      for (const b of (slide.leftBullets ?? []).slice(0, 8)) {
        for (const l of wrapText(`* ${b}`, 44).slice(0, 2)) {
          drawText(l, 74, ly, 13, [tr, tg, tb], 'F1');
          ly += 20;
        }
      }
      let ry = y + 20;
      if (slide.rightTitle) {
        drawText(slide.rightTitle, 512, ry, 16, [ar, ag, ab], 'F2');
        ry += 28;
      }
      for (const b of (slide.rightBullets ?? []).slice(0, 8)) {
        for (const l of wrapText(`* ${b}`, 44).slice(0, 2)) {
          drawText(l, 512, ry, 13, [tr, tg, tb], 'F1');
          ry += 20;
        }
      }
    } else if (slide.layout === 'metrics') {
      const metrics = (slide.metrics ?? []).slice(0, 4);
      const count = Math.max(1, metrics.length);
      const gap = 18;
      const cw = Math.floor((848 - gap * (count - 1)) / count);
      metrics.forEach((m, i) => {
        const cx = 56 + i * (cw + gap);
        drawBox(cx, y + 28, cw, 210, [sr, sg, sb]);
        drawText(m.value.slice(0, 14), cx + 18, y + 66, 28, [ar, ag, ab], 'F2');
        drawText(m.label.slice(0, 24), cx + 18, y + 114, 14, [tr, tg, tb], 'F2');
        if (m.detail) {
          drawText(m.detail.slice(0, 28), cx + 18, y + 142, 11, [mr, mg, mb], 'F1');
        }
      });
    } else if (slide.layout === 'code') {
      const [cr, cg, cb] = hexToRgb01(theme.codeBg);
      drawBox(56, y, 848, 224, [cr, cg, cb]);
      let cy = y + 16;
      for (const line of (slide.code ?? '').split('\n').slice(0, 12)) {
        drawText(line.slice(0, 94), 72, cy, 11, [0.89, 0.91, 0.94], 'F3');
        cy += 16;
      }
      let by = y + 246;
      for (const b of (slide.bullets ?? []).slice(0, 4)) {
        drawText(`* ${b.slice(0, 92)}`, 56, by, 13, [tr, tg, tb], 'F1');
        by += 22;
      }
    } else if (slide.layout === 'blank') {
      let by = y + 8;
      for (const line of wrapText(slide.body ?? '', 84).slice(0, 14)) {
        drawText(line, 56, by, 14, [tr, tg, tb], 'F1');
        by += 22;
      }
    } else {
      let by = y + 8;
      for (const b of (slide.bullets ?? []).slice(0, 10)) {
        for (const l of wrapText(`* ${b}`, 76).slice(0, 2)) {
          drawText(l, 56, by, 16, [tr, tg, tb], 'F1');
          by += 25;
        }
        by += 6;
      }
    }
  }

  drawText(`${idx + 1} / ${total}`, W - 78, H - 28, 10, [mr, mg, mb], 'F1');
  return ops.join('\n');
}

export function buildPresentationPdfBytes(deck: PresentationDeck): Uint8Array {
  const theme = getThemeTokens(deck.theme);
  const slides = deck.slides.length > 0 ? deck.slides : [];
  const objects: string[] = [];
  const addObj = (body: string) => {
    objects.push(body);
    return objects.length;
  };

  // Reserve 1=Catalog, 2=Pages, 3=Helvetica, 4=Helvetica-Bold, 5=Courier
  addObj(''); // 1
  addObj(''); // 2
  addObj('<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'); // 3
  addObj('<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>'); // 4
  addObj('<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>'); // 5

  const pageIds: number[] = [];
  slides.forEach((slide, idx) => {
    const stream = buildPdfSlideStream(slide, theme, idx, slides.length);
    const contentId = addObj(`<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`);
    const pageId = addObj(
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 960 540] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >> /Contents ${contentId} 0 R >>`
    );
    pageIds.push(pageId);
  });

  objects[0] = '<< /Type /Catalog /Pages 2 0 R >>';
  objects[1] = `<< /Type /Pages /Count ${pageIds.length} /Kids [${pageIds.map((id) => `${id} 0 R`).join(' ')}] >>`;

  let pdf = '%PDF-1.4\n';
  const offsets: number[] = [0];
  for (let i = 0; i < objects.length; i++) {
    offsets.push(pdf.length);
    pdf += `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
  }
  const xrefOffset = pdf.length;
  pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (let i = 1; i < offsets.length; i++) {
    pdf += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
  }
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
  return new TextEncoder().encode(pdf);
}

export async function exportPresentationToPdf(
  deck: PresentationDeck,
  opts?: { filename?: string }
): Promise<DeckExportResult> {
  const bytes = buildPresentationPdfBytes(deck);
  const base = sanitizeFilenameBase(opts?.filename || deck.title);
  return saveExportedBytes(bytes, {
    filename: base.toLowerCase().endsWith('.pdf') ? base : `${base}.pdf`,
    mimeType: 'application/pdf',
    description: 'PDF Document (.pdf)',
    extension: 'pdf',
  });
}

// ============================================================================
// 4. Standalone Offline HTML Presentation Exporter
// ============================================================================

function renderStructuredSlideHtml(slide: PresentationSlide, theme: PresentationThemeTokens): string {
  const accent = sanitizeSlideColor(slide.accent) ?? theme.accent;
  const bg = sanitizeSlideBackground(slide.background) ?? theme.bgGradient;
  const styleAttr = `style="--slide-accent:${escapeHtml(accent)};background:${escapeHtml(bg)};"`;

  if (slide.layout === 'title' || slide.layout === 'section') {
    return `<div class="s-canvas s-cover" ${styleAttr}>
      ${slide.kicker ? `<div class="s-kicker">${escapeHtml(slide.kicker)}</div>` : ''}
      <h1 class="s-hero">${escapeHtml(slide.title)}</h1>
      ${slide.subtitle ? `<p class="s-sub">${escapeHtml(slide.subtitle)}</p>` : ''}
    </div>`;
  }
  if (slide.layout === 'quote') {
    return `<div class="s-canvas s-quote" ${styleAttr}>
      <blockquote>“${escapeHtml(slide.quote || slide.body || slide.title)}”</blockquote>
      ${slide.quoteAuthor ? `<cite>— ${escapeHtml(slide.quoteAuthor)}</cite>` : ''}
    </div>`;
  }

  let bodyHtml = '';
  if (slide.layout === 'two_column') {
    bodyHtml = `<div class="s-two-col">
      <div class="s-card"><h3>${escapeHtml(slide.leftTitle || '')}</h3><ul>${(slide.leftBullets ?? [])
        .map((b) => `<li>${escapeHtml(b)}</li>`)
        .join('')}</ul></div>
      <div class="s-card"><h3>${escapeHtml(slide.rightTitle || '')}</h3><ul>${(slide.rightBullets ?? [])
        .map((b) => `<li>${escapeHtml(b)}</li>`)
        .join('')}</ul></div>
    </div>`;
  } else if (slide.layout === 'metrics') {
    bodyHtml = `<div class="s-metrics">${(slide.metrics ?? [])
      .map(
        (m) =>
          `<div class="s-card s-metric"><div class="s-m-val">${escapeHtml(m.value)}</div><div class="s-m-lbl">${escapeHtml(
            m.label
          )}</div>${m.detail ? `<div class="s-m-det">${escapeHtml(m.detail)}</div>` : ''}</div>`
      )
      .join('')}</div>`;
  } else if (slide.layout === 'code') {
    bodyHtml = `<pre class="s-code"><code>${escapeHtml(slide.code ?? '')}</code></pre>${
      slide.bullets?.length
        ? `<ul class="s-bullets s-bullets--compact">${slide.bullets.map((b) => `<li>${escapeHtml(b)}</li>`).join('')}</ul>`
        : ''
    }`;
  } else if (slide.layout === 'blank') {
    bodyHtml = `<div class="s-body">${escapeHtml(slide.body ?? '').replace(/\n/g, '<br/>')}</div>`;
  } else {
    bodyHtml = `<ul class="s-bullets">${(slide.bullets ?? []).map((b) => `<li>${escapeHtml(b)}</li>`).join('')}</ul>`;
  }

  return `<div class="s-canvas s-std" ${styleAttr}>
    <div class="s-head">
      ${slide.kicker ? `<div class="s-kicker">${escapeHtml(slide.kicker)}</div>` : ''}
      <h2>${escapeHtml(slide.title)}</h2>
      ${slide.subtitle ? `<p class="s-sub">${escapeHtml(slide.subtitle)}</p>` : ''}
    </div>
    <div class="s-main">${bodyHtml}</div>
  </div>`;
}

export function buildStandalonePresentationHtml(deck: PresentationDeck): string {
  const theme = getThemeTokens(deck.theme);
  const slidesMarkup = deck.slides
    .map((slide, idx) => {
      const inner =
        slide.kind === 'html' || slide.layout === 'html'
          ? `<iframe class="s-iframe" sandbox="allow-scripts" srcdoc="${escapeHtml(
              buildHtmlSlideSrcdoc(slide, deck)
            )}"></iframe>`
          : renderStructuredSlideHtml(slide, theme);
      return `<section class="deck-slide${idx === 0 ? ' is-active' : ''}" data-idx="${idx}" data-notes="${escapeHtml(
        slide.notes ?? ''
      )}">${inner}</section>`;
    })
    .join('\n');

  return `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>${escapeHtml(deck.title)}</title>
<style>
  :root {
    --bg: ${theme.bg};
    --surface: ${theme.surface};
    --border: ${theme.border};
    --text: ${theme.text};
    --muted: ${theme.muted};
    --accent: ${theme.accent};
    --code-bg: ${theme.codeBg};
  }
  *, *::before, *::after { box-sizing: border-box; }
  html, body { margin: 0; height: 100%; background: #05060a; color: var(--text); font-family: Inter, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; overflow: hidden; }
  .deck-stage { position: fixed; inset: 0; display: flex; align-items: center; justify-content: center; padding: 24px; }
  .deck-slide { display: none; width: min(100vw - 48px, calc((100vh - 88px) * 16 / 9)); aspect-ratio: 16 / 9; border-radius: 14px; overflow: hidden; box-shadow: 0 24px 64px rgba(0,0,0,0.55); border: 1px solid var(--border); position: relative; }
  .deck-slide.is-active { display: block; }
  .s-iframe { width: 100%; height: 100%; border: 0; display: block; background: var(--bg); }
  .s-canvas { width: 100%; height: 100%; padding: 6% 7%; display: flex; flex-direction: column; position: relative; }
  .s-canvas::before { content: ""; position: absolute; top: 0; left: 0; right: 0; height: 4px; background: var(--slide-accent, var(--accent)); }
  .s-cover { justify-content: center; gap: 18px; }
  .s-kicker { font-size: 13px; font-weight: 700; letter-spacing: 0.16em; text-transform: uppercase; color: var(--slide-accent, var(--accent)); }
  .s-hero { margin: 0; font-size: clamp(32px, 4.4vw, 60px); line-height: 1.08; letter-spacing: -0.025em; }
  .s-sub { margin: 6px 0 0; font-size: clamp(15px, 1.5vw, 22px); color: var(--muted); line-height: 1.45; }
  .s-head h2 { margin: 4px 0 0; font-size: clamp(24px, 2.8vw, 40px); line-height: 1.15; }
  .s-main { margin-top: 28px; flex: 1; display: flex; flex-direction: column; justify-content: flex-start; min-height: 0; }
  .s-bullets { margin: 0; padding-left: 24px; display: flex; flex-direction: column; gap: 14px; font-size: clamp(16px, 1.6vw, 23px); line-height: 1.45; }
  .s-bullets--compact { margin-top: 16px; font-size: clamp(14px, 1.3vw, 18px); gap: 8px; }
  .s-two-col { display: grid; grid-template-columns: 1fr 1fr; gap: 22px; flex: 1; }
  .s-card { padding: 24px; border-radius: 14px; background: var(--surface); border: 1px solid var(--border); }
  .s-card h3 { margin: 0 0 12px; color: var(--slide-accent, var(--accent)); font-size: clamp(16px, 1.5vw, 22px); }
  .s-card ul { margin: 0; padding-left: 20px; display: flex; flex-direction: column; gap: 10px; font-size: clamp(14px, 1.3vw, 18px); }
  .s-metrics { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 20px; align-items: stretch; }
  .s-metric { display: flex; flex-direction: column; justify-content: center; gap: 8px; padding: 28px; }
  .s-m-val { font-size: clamp(28px, 3.2vw, 48px); font-weight: 700; color: var(--slide-accent, var(--accent)); }
  .s-m-lbl { font-size: clamp(14px, 1.3vw, 19px); font-weight: 600; }
  .s-m-det { font-size: 13px; color: var(--muted); }
  .s-code { margin: 0; padding: 20px 24px; border-radius: 12px; background: var(--code-bg); color: #e2e8f0; border: 1px solid var(--border); font-family: "JetBrains Mono", ui-monospace, monospace; font-size: clamp(12px, 1.1vw, 16px); line-height: 1.55; overflow: auto; }
  .s-quote { justify-content: center; align-items: center; text-align: center; gap: 22px; }
  .s-quote blockquote { margin: 0; max-width: 82%; font-size: clamp(24px, 2.8vw, 42px); font-style: italic; line-height: 1.3; }
  .s-quote cite { font-style: normal; font-weight: 600; font-size: 18px; color: var(--slide-accent, var(--accent)); }
  .s-body { font-size: clamp(16px, 1.5vw, 22px); line-height: 1.6; }
  .deck-hud { position: fixed; bottom: 14px; left: 50%; transform: translateX(-50%); display: flex; align-items: center; gap: 10px; padding: 6px 14px; border-radius: 999px; background: rgba(15, 18, 28, 0.86); border: 1px solid rgba(255,255,255,0.12); color: #e2e8f0; font-size: 12px; backdrop-filter: blur(12px); }
  .deck-hud button { background: transparent; border: 1px solid rgba(255,255,255,0.16); color: #f8fafc; border-radius: 6px; padding: 3px 10px; cursor: pointer; font-size: 12px; }
  .deck-hud button:hover { background: rgba(255,255,255,0.12); }
  .deck-notes { position: fixed; bottom: 58px; left: 50%; transform: translateX(-50%); width: min(760px, 90vw); padding: 12px 16px; border-radius: 10px; background: rgba(15, 18, 28, 0.94); border: 1px solid rgba(255,255,255,0.16); color: #cbd5e1; font-size: 13px; line-height: 1.5; display: none; }
  .deck-notes.is-open { display: block; }
</style>
</head>
<body>
  <div class="deck-stage">${slidesMarkup}</div>
  <div id="deck-notes" class="deck-notes"></div>
  <div class="deck-hud">
    <button type="button" id="btn-prev">Prev</button>
    <span id="deck-counter">1 / ${deck.slides.length}</span>
    <button type="button" id="btn-next">Next</button>
    <button type="button" id="btn-notes">Notes (N)</button>
  </div>
  <script>
    (function () {
      var slides = Array.prototype.slice.call(document.querySelectorAll('.deck-slide'));
      var counter = document.getElementById('deck-counter');
      var notesEl = document.getElementById('deck-notes');
      var idx = 0;
      var notesOpen = false;
      function render() {
        slides.forEach(function (el, i) { el.classList.toggle('is-active', i === idx); });
        counter.textContent = (idx + 1) + ' / ' + slides.length;
        var note = slides[idx] ? (slides[idx].getAttribute('data-notes') || '') : '';
        notesEl.textContent = note || 'No speaker notes for this slide.';
        notesEl.classList.toggle('is-open', notesOpen);
      }
      function go(delta) {
        idx = Math.max(0, Math.min(slides.length - 1, idx + delta));
        render();
      }
      document.getElementById('btn-prev').addEventListener('click', function () { go(-1); });
      document.getElementById('btn-next').addEventListener('click', function () { go(1); });
      document.getElementById('btn-notes').addEventListener('click', function () { notesOpen = !notesOpen; render(); });
      window.addEventListener('keydown', function (e) {
        if (e.key === 'ArrowRight' || e.key === ' ' || e.key === 'PageDown') { e.preventDefault(); go(1); }
        else if (e.key === 'ArrowLeft' || e.key === 'PageUp') { e.preventDefault(); go(-1); }
        else if (e.key === 'Home') { idx = 0; render(); }
        else if (e.key === 'End') { idx = slides.length - 1; render(); }
        else if (e.key.toLowerCase() === 'n') { notesOpen = !notesOpen; render(); }
      });
      render();
    })();
  </script>
</body>
</html>`;
}

export async function exportPresentationToHtml(
  deck: PresentationDeck,
  opts?: { filename?: string }
): Promise<DeckExportResult> {
  const html = buildStandalonePresentationHtml(deck);
  const bytes = new TextEncoder().encode(html);
  const base = sanitizeFilenameBase(opts?.filename || deck.title);
  return saveExportedBytes(bytes, {
    filename: base.toLowerCase().endsWith('.html') ? base : `${base}.html`,
    mimeType: 'text/html;charset=utf-8',
    description: 'Standalone HTML Presentation (.html)',
    extension: 'html',
  });
}
