import { describe, expect, test } from 'vitest';
import {
  catalogAgeText,
  compareVersions,
  formatElapsed,
  operationLabel,
  parseVersion,
  singleRunner,
} from './operation';

describe('singleRunner', () => {
  test('says a call made while another runs did nothing', async () => {
    const runner = singleRunner();
    let ran = 0;
    const first = runner.run(async () => {
      ran += 1;
    });
    expect(await runner.run(async () => void (ran += 1))).toBe(false);
    expect(await first).toBe(true);
    expect(ran).toBe(1);
    expect(runner.busy()).toBe(false);
  });
});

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

describe('compareVersions', () => {
  test('orders upstream first, then no tag, `ck` builds and dated builds', () => {
    const ascending = [
      '8.5.13',
      '8.5.13-ck2',
      '8.5.13-ck12',
      '8.5.13-20260101-01',
      '8.5.13-20260101-02',
      '8.5.13-20261227-01',
      '8.5.14-ck1',
      '8.10.0-ck1',
    ];
    expect([...ascending].reverse().sort(compareVersions)).toEqual(ascending);
  });

  test("reads PostgreSQL's two-number versions like the others", () => {
    expect(parseVersion('18.7-20261230-01')).toEqual({
      upstream: '18.7',
      build: { kind: 'dated', date: '20261230', number: 1 },
    });
    const ascending = ['17.12-20261230-01', '18.7-20261230-01', '18.7-20261230-02', '18.10-ck1'];
    expect([...ascending].reverse().sort(compareVersions)).toEqual(ascending);
  });
});
