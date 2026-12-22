// Chrome replaces a document it could not load with its own error page. No
// extension may observe or script that page, so nothing on it can be read or
// acted on, but the debugger can still tell what it is and leave it.
export const BLOCKED_BY_CLIENT = "net::ERR_BLOCKED_BY_CLIENT";
const ERROR_PAGE_URL = "chrome-error://chromewebdata/";

// `frame` is a Page.Frame from the debugger. Only an error page has an
// unreachableUrl: the address that failed.
export const isErrorPage = frame => !!frame?.unreachableUrl || frame?.url === ERROR_PAGE_URL;

// A child frame showing an error page can never answer an observer sample.
// Chrome's errorOccurred flag alone is not enough: it is also set when a
// navigation is cancelled and the earlier, still usable document stays.
export function isErrorDocument(frame, injectionError) {
  return frame?.errorOccurred === true && typeof injectionError?.message === "string"
    && /is showing error page|"chrome-error:\/\//.test(injectionError.message)
    || !!frame?.url?.startsWith("chrome-error://");
}
