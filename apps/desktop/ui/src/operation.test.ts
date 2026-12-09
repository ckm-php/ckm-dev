import { describe, expect, test } from 'vitest';
import { catalogAgeText, formatElapsed, operationLabel } from './operation';

describe('operationLabel', () => {
  test('names the action and its exact target', () => {
    expect(operationLabel('Installing', 'php', '8.5.13-ck1')).toBe('Installing php 8.5.13-ck1…');
    expect(operationLabel('Removing', 'nginx', '1.30.8-ck1')).toBe('Removing nginx 1.30.8-ck1…');
  });
});

describe('formatElapsed', () => {
  test('counts seconds under a minute', () => {
    expect(formatElapsed(0)).toBe('0 s');
    expect(formatElapsed(34)).toBe('34 s');
    expect(formatElapsed(59.9)).toBe('59 s');
  });

  test('switches to minutes and zero-padded seconds', () => {
    expect(formatElapsed(60)).toBe('1 m 00 s');
    expect(formatElapsed(65)).toBe('1 m 05 s');
    expect(formatElapsed(305)).toBe('5 m 05 s');
  });

  test('never shows a negative time', () => {
    expect(formatElapsed(-3)).toBe('0 s');
  });
});

describe('the catalog wording', () => {
  test('the age line counts minutes and hours', () => {
    expect(catalogAgeText(null)).toBe('not fetched yet');
    expect(catalogAgeText(30)).toBe('under a minute old');
    expect(catalogAgeText(60)).toBe('1 minute old');
    expect(catalogAgeText(125)).toBe('2 minutes old');
    expect(catalogAgeText(7200)).toBe('2 hours old');
  });
});
