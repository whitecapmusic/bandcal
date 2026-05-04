import { describe, it, expect, vi } from 'vitest';
import { parseLocalISO, parseTimeFromISO, buildLocalISO } from '@/lib/dates';

describe('parseLocalISO', () => {
  it('should parse ISO string with Z suffix into local Date', () => {
    // Arrange
    const iso = '2026-03-15T18:00:00.000Z';

    // Act
    const result = parseLocalISO(iso);

    // Assert
    expect(result.getHours()).toBe(18);
    expect(result.getMinutes()).toBe(0);
  });

  it('should preserve year, month, and day from ISO string', () => {
    // Arrange
    const iso = '2026-03-15T18:00:00.000Z';

    // Act
    const result = parseLocalISO(iso);

    // Assert
    expect(result.getFullYear()).toBe(2026);
    expect(result.getMonth()).toBe(2); // March = index 2
    expect(result.getDate()).toBe(15);
  });

  it('should warn when ISO string is missing Z suffix', () => {
    // Arrange
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const isoNoZ = '2026-03-15T18:00:00.000';

    // Act
    parseLocalISO(isoNoZ);

    // Assert
    expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining('expected trailing Z'));
    warnSpy.mockRestore();
  });

  it('should handle ISO string without milliseconds', () => {
    // Arrange
    const iso = '2026-03-15T18:00:00Z';

    // Act
    const result = parseLocalISO(iso);

    // Assert
    expect(result.getHours()).toBe(18);
    expect(result.getMinutes()).toBe(0);
    expect(result.getDate()).toBe(15);
  });

  it('should throw with German error message on garbage input', () => {
    expect(() => parseLocalISO('foo')).toThrow(/Ungültiges Datum/);
  });

  it('should throw on empty string', () => {
    expect(() => parseLocalISO('')).toThrow();
  });

  it('should throw on Invalid Date string', () => {
    expect(() => parseLocalISO('Invalid')).toThrow();
  });

  it('should include the input string in the thrown error message', () => {
    expect(() => parseLocalISO('garbage')).toThrow(/"garbage"/);
  });
});

describe('parseTimeFromISO', () => {
  it('should return HH:mm string from ISO', () => {
    // Arrange
    const iso = '2026-03-15T09:30:00.000Z';

    // Act
    const result = parseTimeFromISO(iso);

    // Assert
    expect(result).toBe('09:30');
  });

  it('should pad single-digit hours and minutes', () => {
    // Arrange
    const iso = '2026-01-01T05:07:00.000Z';

    // Act
    const result = parseTimeFromISO(iso);

    // Assert
    expect(result).toBe('05:07');
  });
});

describe('buildLocalISO', () => {
  it('should combine date and time into ISO string with Z suffix', () => {
    // Arrange
    const date = new Date(2026, 2, 15); // March 15
    const time = '19:00';

    // Act
    const result = buildLocalISO(date, time);

    // Assert
    expect(result).toBe('2026-03-15T19:00:00.000Z');
  });

  it('should round-trip correctly with parseLocalISO and parseTimeFromISO', () => {
    // Arrange — the Phase 12-04 buildLocalISO bug fix ensures this works
    const originalIso = '2026-03-15T19:00:00.000Z';

    // Act
    const parsed = parseLocalISO(originalIso);
    const time = parseTimeFromISO(originalIso);
    const rebuilt = buildLocalISO(parsed, time);

    // Assert
    expect(rebuilt).toBe(originalIso);
  });

  it('should pad single-digit month and day', () => {
    // Arrange
    const date = new Date(2026, 0, 5); // January 5
    const time = '08:00';

    // Act
    const result = buildLocalISO(date, time);

    // Assert
    expect(result).toBe('2026-01-05T08:00:00.000Z');
  });
});
