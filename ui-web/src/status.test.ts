import { describe, expect, it } from "vitest";
import {
    isActivePublishedFile,
    isActiveSubscribedFile,
    isTerminalPublishedFile,
    isTerminalSubscribedFile,
    percent,
    safeRedirect,
} from "./status";

describe("status", () => {
    it("offers cancel for active rows and delete for terminal rows, and neither while finalizing", () => {
        expect(isActivePublishedFile("Processing")).toBe(true);
        expect(isTerminalPublishedFile("Committed")).toBe(true);
        expect(isActiveSubscribedFile("Downloading")).toBe(true);
        expect(isTerminalSubscribedFile("Completed")).toBe(true);
        expect(isActiveSubscribedFile("Finalizing") || isTerminalSubscribedFile("Finalizing")).toBe(false);
    });

    it("computes progress without dividing by zero", () => {
        expect(percent(0, 0)).toBe(0);
        expect(percent(1, 3)).toBe(33);
        expect(percent(5, 3)).toBe(100);
    });

    it("keeps only same-origin redirects", () => {
        expect(safeRedirect("/published-files/abc")).toBe("/published-files/abc");
        expect(safeRedirect("//evil.example")).toBe("/published-files");
        expect(safeRedirect("https://evil.example")).toBe("/published-files");
        expect(safeRedirect("/\\evil.example")).toBe("/published-files");
        expect(safeRedirect(undefined)).toBe("/published-files");
    });
});
