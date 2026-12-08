import { describe, expect, it } from 'vitest';
import { applyOperatorSuggestion, lastSearchWord, operatorSuggestions, searchOperatorHelp } from './searchOperators';

const help = searchOperatorHelp((key) => key);

describe('search operator help', () => {
  it('lists every operator once, with a description', () => {
    const examples = help.map((entry) => entry.example);
    expect(new Set(examples).size).toBe(examples.length);
    expect(help.every((entry) => entry.description.startsWith('search.operators.'))).toBe(true);
    for (const name of ['account:', 'list:', 'filename:', 'larger:', 'smaller:', 'newer_than:', 'older_than:', ' OR ']) {
      expect(examples.some((example) => example.includes(name)), name).toBe(true);
    }
  });

  it('suggests operators for the word being typed only', () => {
    expect(operatorSuggestions('', help)).toEqual([]);
    expect(operatorSuggestions('f', help)).toEqual([]);
    expect(operatorSuggestions('fil', help)).toEqual(['filename:*.pdf']);
    expect(operatorSuggestions('plan la', help)).toEqual(['larger:5M']);
    expect(operatorSuggestions('plan ', help)).toEqual([]);
    expect(operatorSuggestions('is:', help)).toContain('is:read');
    expect(operatorSuggestions('is:s', help)).toEqual(['is:starred', 'is:snoozed']);
    expect(operatorSuggestions('a or', help)).toEqual(['OR']);
    expect(operatorSuggestions('a OR', help)).toEqual([]);
    expect(operatorSuggestions('"a b', help)).toEqual([]);
  });

  it('replaces the typed word', () => {
    expect(lastSearchWord('a fil')).toBe('fil');
    expect(applyOperatorSuggestion('a fil', 'filename:*.pdf')).toBe('a filename:*.pdf');
    expect(applyOperatorSuggestion('', 'is:read')).toBe('is:read');
  });
});
