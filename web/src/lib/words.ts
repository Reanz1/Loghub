/** "1 minute", "2 minutes": a count and its unit, the unit pluralised with a plain `s`. */
export const plural = (n: number, unit: string): string => `${n} ${unit}${n === 1 ? '' : 's'}`;
