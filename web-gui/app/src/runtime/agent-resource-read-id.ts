let sequence = 0;

/** Orders route admission and selected-resource reads within this page. */
export function nextAgentResourceReadId(): number {
  return ++sequence;
}
