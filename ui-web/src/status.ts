import type { PublishedFile, SubscribedFile } from "./api";

export type PublishedFileStatus = PublishedFile["status"];
export type SubscribedFileStatus = SubscribedFile["status"];

const activePublishedFile: readonly PublishedFileStatus[] = ["Receiving", "Pending", "Processing"];
const activeSubscribedFile: readonly SubscribedFileStatus[] = ["Downloading", "Decoding"];

// Active rows may be canceled and terminal rows may be deleted. Finalizing is neither:
// placement is already running, and the daemon answers 409 to both. A row is polled until it is terminal.
export const isActivePublishedFile = (status: PublishedFileStatus) => activePublishedFile.includes(status);
export const isActiveSubscribedFile = (status: SubscribedFileStatus) => activeSubscribedFile.includes(status);
export const isTerminalSubscribedFile = (status: SubscribedFileStatus) =>
    status === "Completed" || status === "Failed" || status === "Canceled";
export const isTerminalPublishedFile = (status: PublishedFileStatus) =>
    status === "Committed" || status === "Failed" || status === "Canceled";

export const POLL_ITEM_MS = 1000;
export const POLL_LIST_MS = 5000;

export function itemRefetchInterval(terminal: boolean) {
    return terminal ? false : POLL_ITEM_MS;
}

export function percent(done: number, total: number) {
    return total === 0 ? 0 : Math.min(100, Math.floor((done / total) * 100));
}

// Returns a same-origin path or the fallback, so a crafted redirect cannot leave the site.
export function safeRedirect(value: unknown, fallback = "/published-files") {
    if (typeof value !== "string") return fallback;
    if (!value.startsWith("/") || value.startsWith("//") || value.includes("\\")) return fallback;
    return value;
}
