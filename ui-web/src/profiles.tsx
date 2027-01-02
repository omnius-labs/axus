import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { ApiError, api, isNotFound, type Profile, unwrap } from "./api";
import { messages } from "./messages";
import { type ProfileListName, type ProfileLists, withoutProfileId, withProfileId } from "./profile-lists";
import { POLL_LIST_MS } from "./status";
import { buttonClass, CopyBox, dangerClass, ErrorText, Field, formatTime } from "./ui";

const profilesKey = ["profiles"] as const;
const profileKey = (id: string) => ["profile", id] as const;

export function ProfilesScreen() {
    const queryClient = useQueryClient();
    const navigate = useNavigate();
    const [name, setName] = useState("");
    const { data, error } = useQuery({
        queryKey: profilesKey,
        queryFn: async () => unwrap(await api.GET("/profiles"), messages.errors.generic).profiles,
        refetchInterval: POLL_LIST_MS,
    });
    const create = useMutation({
        mutationFn: async () =>
            unwrap(await api.POST("/profiles", { body: { name: name.trim() } }), messages.profiles.createFailed),
        onSuccess: async (created) => {
            await queryClient.invalidateQueries({ queryKey: profilesKey });
            await navigate({ to: "/profiles/$profileId", params: { profileId: created.id } });
        },
    });
    return (
        <section className="flex flex-col gap-4">
            <h2 className="text-lg font-semibold">{messages.profiles.title}</h2>
            <form
                className="flex gap-2"
                onSubmit={(event) => {
                    event.preventDefault();
                    create.mutate();
                }}
            >
                <input
                    className="flex-1 border p-2"
                    value={name}
                    onChange={(event) => setName(event.target.value)}
                    required
                    pattern="[A-Za-z0-9._\-]{1,32}"
                    title={messages.profiles.nameHint}
                    placeholder={messages.profiles.name}
                    aria-label={messages.profiles.name}
                />
                <button className={buttonClass} type="submit" disabled={create.isPending}>
                    {messages.profiles.create}
                </button>
            </form>
            <ErrorText error={create.error ?? error} />
            <table className="w-full border-collapse text-left">
                <thead>
                    <tr className="border-b">
                        <th>{messages.profiles.id}</th>
                        <th>{messages.common.status}</th>
                        <th>{messages.common.updatedAt}</th>
                    </tr>
                </thead>
                <tbody>
                    {data?.map((item) => (
                        <tr key={item.id} className="border-b">
                            <td className="break-all">
                                <Link to="/profiles/$profileId" params={{ profileId: item.id }} className="underline">
                                    {item.id}
                                </Link>
                            </td>
                            <td>{item.active && messages.profiles.active}</td>
                            <td>{formatTime(item.updatedAt)}</td>
                        </tr>
                    ))}
                </tbody>
            </table>
        </section>
    );
}

export function ProfileDetailScreen({ id }: { id: string }) {
    const queryClient = useQueryClient();
    const { data, error } = useQuery({
        queryKey: profileKey(id),
        queryFn: async () =>
            unwrap(
                await api.GET("/profiles/{profileId}", { params: { path: { profileId: id } } }),
                messages.errors.generic,
            ),
    });
    const store = async (profile: Profile) => {
        queryClient.setQueryData(profileKey(id), profile);
        await queryClient.invalidateQueries({ queryKey: profilesKey });
    };
    const activate = useMutation({
        mutationFn: async () =>
            unwrap(
                await api.POST("/profiles/{profileId}/activate", { params: { path: { profileId: id } } }),
                messages.profiles.activateFailed,
            ),
        onSuccess: store,
    });
    const save = useMutation({
        // The update replaces every list, so the ones this screen does not edit go back as they were read.
        mutationFn: async ({ profile, lists }: { profile: Profile; lists: ProfileLists }) => {
            const { version, fileRefs, messages: posts } = profile;
            return unwrap(
                await api.PUT("/profiles/{profileId}", {
                    params: { path: { profileId: id } },
                    body: { version, fileRefs, messages: posts, ...lists },
                }),
                messages.profiles.saveFailed,
            );
        },
        onSuccess: store,
        onError: async (error) => {
            if (isConflict(error)) await queryClient.invalidateQueries({ queryKey: profileKey(id) });
        },
    });

    if (isNotFound(error)) {
        return (
            <section className="flex flex-col gap-3">
                <ErrorText error={error} />
                <Link to="/profiles" className="underline">
                    {messages.common.back}
                </Link>
            </section>
        );
    }
    if (!data)
        return (
            <section>
                <ErrorText error={error} />
                {!error && <p>{messages.common.loading}</p>}
            </section>
        );

    // Both operations report in one place, so each one clears what the other reported before.
    // A reset also drops the result of a running operation, so only one runs at a time.
    const pending = activate.isPending || save.isPending;
    const change = (lists: ProfileLists) => {
        activate.reset();
        return save.mutateAsync({ profile: data, lists }).then(
            () => true,
            () => false,
        );
    };
    return (
        <section className="flex flex-col gap-4">
            <div className="flex items-center gap-3">
                <Link to="/profiles" className="underline">
                    {messages.common.back}
                </Link>
                <h2 className="text-lg font-semibold">{data.id.split("@")[0]}</h2>
            </div>
            <CopyBox text={data.id} />
            <dl>
                <Field label={messages.common.status}>
                    {data.active ? messages.profiles.active : messages.profiles.inactive}
                </Field>
                <Field label={messages.profiles.fileRefs}>{data.fileRefs.length}</Field>
                <Field label={messages.profiles.messages}>{data.messages.length}</Field>
                <Field label={messages.common.updatedAt}>{formatTime(data.updatedAt)}</Field>
            </dl>
            {!data.active && (
                <div>
                    <button
                        type="button"
                        className={buttonClass}
                        disabled={pending}
                        onClick={() => {
                            save.reset();
                            activate.mutate();
                        }}
                    >
                        {messages.profiles.activate}
                    </button>
                </div>
            )}
            {isConflict(save.error) ? (
                <p role="alert" className="text-red-600">
                    {messages.profiles.conflict(save.error.message)}
                </p>
            ) : (
                <ErrorText error={save.error ?? activate.error} />
            )}
            <ProfileListSection name="trusted" lists={data} pending={pending} change={change} />
            <ProfileListSection name="blocked" lists={data} pending={pending} change={change} />
        </section>
    );
}

function isConflict(error: unknown): error is ApiError {
    return error instanceof ApiError && error.status === 409;
}

function ProfileListSection({
    name,
    lists,
    pending,
    change,
}: {
    name: ProfileListName;
    lists: ProfileLists;
    pending: boolean;
    change: (lists: ProfileLists) => Promise<boolean>;
}) {
    const [id, setId] = useState("");
    const text = messages.profiles[name];
    const other = name === "trusted" ? "blocked" : "trusted";
    return (
        <section className="flex flex-col gap-2" aria-label={text.title}>
            <h3 className="font-semibold">{text.title}</h3>
            <form
                className="flex gap-2"
                onSubmit={async (event) => {
                    event.preventDefault();
                    if (await change(withProfileId(lists, name, id.trim()))) setId("");
                }}
            >
                <input
                    className="flex-1 border p-2 font-mono"
                    value={id}
                    onChange={(event) => setId(event.target.value)}
                    placeholder={messages.profiles.id}
                    aria-label={messages.profiles.id}
                />
                <button className={buttonClass} type="submit" disabled={pending || !id.trim()}>
                    {text.add}
                </button>
            </form>
            {lists[name].length === 0 && <p>{messages.common.none}</p>}
            <ul>
                {lists[name].map((entry) => (
                    <li key={entry} className="flex items-center gap-2 border-b py-1">
                        <span className="flex-1 break-all font-mono text-xs">{entry}</span>
                        <button
                            type="button"
                            className="border px-3 py-1 disabled:opacity-50"
                            disabled={pending}
                            onClick={() => change(withProfileId(lists, other, entry))}
                        >
                            {messages.profiles[other].add}
                        </button>
                        <button
                            type="button"
                            className={dangerClass}
                            disabled={pending}
                            onClick={() => change(withoutProfileId(lists, entry))}
                        >
                            {messages.profiles.remove}
                        </button>
                    </li>
                ))}
            </ul>
        </section>
    );
}
