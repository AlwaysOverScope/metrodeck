import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildTerminalTheme,
  terminalContrastRatioForMode,
} from '../src/utils/terminalTheme.ts';

test('buildTerminalTheme adapts background, foreground, and cursor to dark presets', () => {
  const oled = buildTerminalTheme('dark', 'oled-ink');
  const neutral = buildTerminalTheme('dark', 'neutral-studio');
  const warm = buildTerminalTheme('dark', 'warm-carbon');
  const phosphor = buildTerminalTheme('dark', 'tactical-phosphor');

  assert.equal(oled.background, '#000000');
  assert.equal(oled.cursor, '#8B7DFF');

  assert.equal(neutral.background, '#171717');
  assert.equal(neutral.foreground, '#ECECEC');
  assert.equal(neutral.cursor, '#EAEAEA');

  assert.equal(warm.background, '#100F0D');
  assert.equal(warm.cursor, '#DF7B4B');

  assert.equal(phosphor.background, '#050807');
  assert.equal(phosphor.cursor, '#22E58A');
  assert.equal(terminalContrastRatioForMode('dark'), 7);
});

test('buildTerminalTheme produces high-contrast light paper surfaces for light presets', () => {
  const lightOled = buildTerminalTheme('light', 'oled-ink');
  const lightNeutral = buildTerminalTheme('light', 'neutral-studio');
  const lightWarm = buildTerminalTheme('light', 'warm-carbon');
  const lightNordic = buildTerminalTheme('light', 'nordic-slate');

  assert.equal(lightOled.background, '#F4F5F9');
  assert.equal(lightOled.foreground, '#161820');
  assert.equal(lightOled.cursor, '#5B4BEB');
  assert.equal(lightOled.selectionForeground, '#161820');

  assert.equal(lightNeutral.background, '#F7F7F5');
  assert.equal(lightNeutral.foreground, '#171717');
  assert.equal(lightNeutral.cursor, '#171717');

  assert.equal(lightWarm.background, '#F9F6F0');
  assert.equal(lightWarm.foreground, '#241F1A');
  assert.equal(lightWarm.cursor, '#C45D2F');

  assert.equal(lightNordic.background, '#F4F8FB');
  assert.equal(lightNordic.cursor, '#0D9488');
  assert.equal(terminalContrastRatioForMode('light'), 4.5);
});

test('buildTerminalTheme honors live CSS custom property overrides and derives selection RGBA', () => {
  const custom = buildTerminalTheme('light', 'obsidian-glass', {
    bg: '#F7F9FC',
    fg: '#0F172A',
    accent: '#0066FF',
    green: '#057A55',
  });

  assert.equal(custom.background, '#F7F9FC');
  assert.equal(custom.foreground, '#0F172A');
  assert.equal(custom.cursor, '#0066FF');
  assert.equal(custom.cursorAccent, '#F7F9FC');
  assert.equal(custom.selectionBackground, 'rgba(0, 102, 255, 0.22)');
  assert.equal(custom.green, '#057A55');
});
