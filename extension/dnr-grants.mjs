const web = "^https?://";
const label = "[a-z0-9-]+";
const defaultPort = "\\.?/";
const regex = (regexFilter, extra) => ({ regexFilter, isUrlFilterCaseSensitive: true, ...extra });
const rule = (priority, type, condition) => ({ priority, action: { type }, condition });
const MAX_PUBLIC_RULE_LABEL = 31;

// Whether the rules for public sites stop this host although it is public.
export const exceedsPublicRuleLabel = host => host.split(".").some(part => part.length > MAX_PUBLIC_RULE_LABEL);

export const EXACT_GRANT_PRIORITY = 6;
export const domainAllow = domains => rule(EXACT_GRANT_PRIORITY, "allow", regex(
  "^https://[a-z0-9.-]*[a-z0-9]/", { requestDomains: domains },
));

// Chrome matches requestDomains against the host and all its subdomains.
// Group public suffix list rows by depth so one regex can enforce the
// corresponding number of labels for the entire group.
function collect(list) {
  const normal = new Map(), wildcard = new Map(), exceptions = [], initiators = new Set();
  for (const line of list.split(/\r?\n/)) {
    if (!line || line.startsWith("//")) continue;
    const bare = line.replace(/^!|^\*\./, "");
    const labels = bare.split(".");
    // The pinned list uses ASCII DNS labels, including punycode where needed.
    if (labels.some(part => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(part))) throw new Error("Invalid public suffix");
    initiators.add(labels.at(-1));
    if (line.startsWith("!")) exceptions.push(bare);
    else {
      const groups = line.startsWith("*.") ? wildcard : normal;
      const depth = labels.length + (groups === wildcard ? 1 : 0);
      if (!groups.has(depth)) groups.set(depth, []);
      groups.get(depth).push(bare);
    }
  }
  return { normal, wildcard, exceptions, initiators };
}

export function publicSiteRules({ rules, excluded_suffixes }) {
  const { normal, wildcard, exceptions, initiators } = collect(rules);
  const templates = [];
  for (const groups of [normal, wildcard]) {
    for (const [depth, requestDomains] of groups) {
      // The allow needs a registrable label beyond the suffix. A bare suffix
      // may also be below a shorter suffix; the block wins in that case.
      templates.push(rule(2, "allow", regex(`${web}(?:${label}\\.){${depth},}${label}${defaultPort}`, { requestDomains })));
      templates.push(rule(3, "block", regex(`${web}(?:${label}\\.){${depth - 1}}${label}${defaultPort}`, { requestDomains })));
    }
  }
  if (exceptions.length) {
    templates.push(rule(4, "allow", regex(`${web}(?:${label}\\.)*${label}${defaultPort}`, { requestDomains: exceptions })));
  }
  // These restrictions apply even to an exception, but not to a separately
  // approved exact origin or domain. A slash after the hostname rejects ports.
  if (excluded_suffixes.length) templates.push(rule(5, "block", { requestDomains: excluded_suffixes }));
  templates.push(rule(5, "block", regex(`${web}(?:${label}\\.)*(?:-[a-z0-9-]*|${label}-)(?:\\.|/)`)));
  // Chrome's regex memory limit rejects the exact 63-character DNS label
  // bound. A configured proxy can receive even an overlong hostname, so stop
  // conservatively at a length this filter can represent. Only the public-site
  // allow is narrowed; a separately granted origin or domain still wins.
  templates.push(rule(5, "block", regex(`${web}(?:[-.0-z]*\\.)?[-0-z]{${MAX_PUBLIC_RULE_LABEL + 1}}`)));
  templates.push(rule(5, "block", regex(`${web}(?:${label}\\.)*(?:[0-9]+|0x[a-z0-9-]*)${defaultPort}`)));
  return { templates, initiators };
}
