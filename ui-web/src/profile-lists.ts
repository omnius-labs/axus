import type { Profile } from "./api";

export type ProfileListName = "trusted" | "blocked";
export type ProfileLists = Pick<Profile, ProfileListName>;

export function withoutProfileId(lists: ProfileLists, id: string): ProfileLists {
    return {
        trusted: lists.trusted.filter((entry) => entry !== id),
        blocked: lists.blocked.filter((entry) => entry !== id),
    };
}

// The daemon rejects an ID that is in both lists, so an ID that enters one list leaves the other.
export function withProfileId(lists: ProfileLists, name: ProfileListName, id: string): ProfileLists {
    if (lists[name].includes(id)) return lists;
    const rest = withoutProfileId(lists, id);
    return { ...rest, [name]: [...rest[name], id] };
}
