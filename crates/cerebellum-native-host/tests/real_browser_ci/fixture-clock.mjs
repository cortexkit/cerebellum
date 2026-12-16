// Only in the disposable browser used by this test. Count completed checks;
// never change an action, read from the page, or change which events count.
export function measure(epochs) {
  const accept = epochs.accept.bind(epochs);
  const stats = { samples: 0, replacements: 0, conflicts: 0, inputs: 0, counted: 0, marked: 0, late: 0, missing: 0, groups: [] };
  epochs.accept = (tab, frame, observation, request, receipt) => {
    const record = epochs.record(tab);
    const prior = record.documents.get(frame);
    const before = record.epoch;
    const result = accept(tab, frame, observation, request, receipt);
    const after = record.documents.get(frame);
    if (after === prior || !after) return result;
    if (request) stats.samples++;
    const same = prior?.documentId === after.documentId;
    if (prior && !same) stats.replacements++;
    if (same && prior.bounds && !after.bounds) stats.conflicts++;
    const added = after.sequence - (same ? prior.sequence : 0);
    if (!added) return result;
    stats.inputs += added;
    stats.counted += record.epoch - before;
    const action = record.actions.at(-1);
    const events = observation.interactions.slice(-added);
    if (action?.marker) {
      for (const event of events) {
        if (observation.marker?.id !== action.marker.id) stats.missing++;
        else if (event.sequence <= observation.marker.sequence) stats.late++;
        else stats.marked++;
      }
    }
    const at = events[0].at;
    const { bounds } = after;
    const us = ms => Math.round(ms * 1000);
    if (stats.groups.length < 64) stats.groups.push({
      events: events.map(event => event.kind), counted: record.epoch - before,
      direct: !!request, known: !!(same && prior.bounds), receipt: !!receipt && receipt === action,
      marked: !!action?.marker && observation.marker?.id === action.marker.id && observation.marker.sequence < events[0].sequence,
      width_us: bounds && us(bounds.high - bounds.low),
      first_minus_start_us: action && bounds && us(at - bounds.high - action.start),
      end_minus_last_us: action?.end != null && bounds ? us(action.end - (events.at(-1).at - bounds.low)) : null,
    });
    return result;
  };
  return stats;
}
