import { describe, expect, it } from "vitest";
import { withoutProfileId, withProfileId } from "./profile-lists";

describe("profile lists", () => {
    it("keeps an ID in at most one list", () => {
        const lists = { trusted: ["a", "b"], blocked: ["c"] };
        expect(withProfileId(lists, "trusted", "d")).toEqual({ trusted: ["a", "b", "d"], blocked: ["c"] });
        expect(withProfileId(lists, "trusted", "a")).toEqual(lists);
        expect(withProfileId(lists, "blocked", "a")).toEqual({ trusted: ["b"], blocked: ["c", "a"] });
        expect(withProfileId(lists, "trusted", "c")).toEqual({ trusted: ["a", "b", "c"], blocked: [] });
        expect(withoutProfileId(lists, "c")).toEqual({ trusted: ["a", "b"], blocked: [] });
    });
});
