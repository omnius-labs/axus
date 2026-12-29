import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import { api, isNotFound, type PublishedFile, unwrap } from "./api";
import { LibraryPicker } from "./library";
import { messages } from "./messages";
import { isActivePublishedFile, isTerminalPublishedFile, itemRefetchInterval, POLL_LIST_MS } from "./status";
import { buttonClass, CopyBox, dangerClass, ErrorText, Field, formatTime, ProgressBar } from "./ui";
import { uploadContent } from "./upload";

const publishedFilesKey = ["publishedFiles"] as const;

export function usePublishedFileList() {
    return useQuery({
        queryKey: publishedFilesKey,
        queryFn: async () => unwrap(await api.GET("/published-files"), messages.errors.generic).publishedFiles,
        refetchInterval: POLL_LIST_MS,
    });
}

function usePublishedFile(id: string) {
    return useQuery({
        queryKey: ["publishedFile", id],
        queryFn: async () =>
            unwrap(
                await api.GET("/published-files/{publishedFileId}", { params: { path: { publishedFileId: id } } }),
                messages.errors.generic,
            ),
        refetchInterval: (query) =>
            isNotFound(query.state.error)
                ? false
                : itemRefetchInterval(!!query.state.data && isTerminalPublishedFile(query.state.data.status)),
    });
}

function shareText(item: PublishedFile) {
    return `${messages.common.rootHash}: ${item.rootHash}\n${messages.common.name}: ${item.fileName}`;
}

// Sends a file from the stored offset while the page is open. A page unload warns the user,
// and the published file stays `Receiving` so a later visit resumes it.
function useUploader() {
    const queryClient = useQueryClient();
    const controller = useRef<AbortController | null>(null);
    const [uploading, setUploading] = useState(false);
    const [error, setError] = useState<unknown>(null);
    const [received, setReceived] = useState(0);

    useEffect(() => {
        if (!uploading) return;
        const warn = (event: BeforeUnloadEvent) => {
            event.preventDefault();
            event.returnValue = messages.publishedFiles.leaveWarning;
        };
        window.addEventListener("beforeunload", warn);
        return () => window.removeEventListener("beforeunload", warn);
    }, [uploading]);

    useEffect(() => () => controller.current?.abort(), []);

    const upload = async (id: string, file: File) => {
        controller.current?.abort();
        const current = new AbortController();
        controller.current = current;
        setError(null);
        setUploading(true);
        try {
            await uploadContent({ id, file, signal: current.signal, onProgress: setReceived });
            return true;
        } catch (cause) {
            if (!current.signal.aborted) setError(cause);
            return false;
        } finally {
            setUploading(false);
            await queryClient.invalidateQueries({ queryKey: publishedFilesKey });
        }
    };
    return { upload, uploading, error, received };
}

export function PublishedFilesScreen() {
    const { data, error } = usePublishedFileList();
    return (
        <section className="flex flex-col gap-4">
            <div className="flex items-center justify-between">
                <h2 className="text-lg font-semibold">{messages.publishedFiles.title}</h2>
                <Link to="/published-files/new" className={buttonClass}>
                    {messages.publishedFiles.new}
                </Link>
            </div>
            <ErrorText error={error} />
            {data?.length === 0 && <p>{messages.publishedFiles.empty}</p>}
            <table className="w-full border-collapse text-left">
                <thead>
                    <tr className="border-b">
                        <th>{messages.common.name}</th>
                        <th>{messages.common.status}</th>
                        <th>{messages.common.progress}</th>
                        <th>{messages.common.rootHash}</th>
                        <th>{messages.common.createdAt}</th>
                    </tr>
                </thead>
                <tbody>
                    {data?.map((item) => (
                        <tr key={item.id} className="border-b">
                            <td>
                                <Link
                                    to="/published-files/$publishedFileId"
                                    params={{ publishedFileId: item.id }}
                                    className="underline"
                                >
                                    {item.fileName}
                                </Link>
                            </td>
                            <td>{item.status}</td>
                            <td>
                                {item.status === "Receiving" && (
                                    <ProgressBar done={item.receivedBytes} total={item.size} />
                                )}
                            </td>
                            <td className="max-w-48 truncate font-mono text-xs">{item.rootHash ?? ""}</td>
                            <td>{formatTime(item.createdAt)}</td>
                        </tr>
                    ))}
                </tbody>
            </table>
        </section>
    );
}

export function NewPublishedFileScreen() {
    const navigate = useNavigate();
    const queryClient = useQueryClient();
    const [file, setFile] = useState<File | null>(null);
    const uploader = useUploader();
    const create = useMutation({
        mutationFn: async (chosen: File) => {
            const created = unwrap(
                await api.POST("/published-files", { body: { fileName: chosen.name, size: chosen.size } }),
                messages.publishedFiles.createFailed,
            );
            await queryClient.invalidateQueries({ queryKey: publishedFilesKey });
            if (await uploader.upload(created.id, chosen))
                await navigate({ to: "/published-files/$publishedFileId", params: { publishedFileId: created.id } });
        },
    });
    const busy = create.isPending || uploader.uploading;
    return (
        <section className="flex flex-col gap-6">
            <h2 className="text-lg font-semibold">{messages.publishedFiles.new}</h2>
            <div className="flex flex-col gap-2 border p-3">
                <h3 className="font-medium">{messages.publishedFiles.upload}</h3>
                <div className="flex gap-2">
                    <input
                        type="file"
                        aria-label={messages.publishedFiles.upload}
                        onChange={(event) => setFile(event.target.files?.[0] ?? null)}
                    />
                    <button
                        type="button"
                        className={buttonClass}
                        disabled={!file || busy}
                        onClick={() => file && create.mutate(file)}
                    >
                        {busy ? messages.publishedFiles.uploading : messages.publishedFiles.publish}
                    </button>
                </div>
                {file && uploader.uploading && <ProgressBar done={uploader.received} total={file.size} />}
                <ErrorText error={create.error ?? uploader.error} />
            </div>
            <div className="flex flex-col gap-2">
                <h3 className="font-medium">{messages.publishedFiles.library}</h3>
                <LibraryPicker />
            </div>
        </section>
    );
}

export function PublishedFileDetailScreen({ id }: { id: string }) {
    const navigate = useNavigate();
    const queryClient = useQueryClient();
    const { data, error } = usePublishedFile(id);
    const uploader = useUploader();
    const [resumeError, setResumeError] = useState("");
    const done = async () => {
        await queryClient.invalidateQueries({ queryKey: publishedFilesKey });
        await queryClient.invalidateQueries({ queryKey: ["publishedFile", id] });
    };
    const cancel = useMutation({
        mutationFn: async () =>
            unwrap(
                await api.POST("/published-files/{publishedFileId}/cancel", {
                    params: { path: { publishedFileId: id } },
                }),
                messages.publishedFiles.cancelFailed,
            ),
        onSuccess: done,
    });
    const remove = useMutation({
        mutationFn: async () => {
            const { response, error } = await api.DELETE("/published-files/{publishedFileId}", {
                params: { path: { publishedFileId: id } },
            });
            if (!response.ok) throw new Error(error?.message ?? messages.publishedFiles.deleteFailed);
        },
        onSuccess: async () => {
            queryClient.removeQueries({ queryKey: ["publishedFile", id] });
            await queryClient.invalidateQueries({ queryKey: publishedFilesKey });
            await navigate({ to: "/published-files" });
        },
    });

    if (isNotFound(error)) {
        return (
            <section className="flex flex-col gap-3">
                <ErrorText error={error} />
                <Link to="/published-files" className="underline">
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

    const resume = (chosen: File | undefined) => {
        setResumeError("");
        if (!chosen) return;
        if (chosen.name !== data.fileName || chosen.size !== data.size) {
            setResumeError(messages.publishedFiles.resumeMismatch);
            return;
        }
        void uploader.upload(id, chosen);
    };
    const confirmDelete = () => {
        if (data.status !== "Committed" || window.confirm(messages.publishedFiles.deleteCommitted)) remove.mutate();
    };
    return (
        <section className="flex flex-col gap-4">
            <div className="flex items-center gap-3">
                <Link to="/published-files" className="underline">
                    {messages.common.back}
                </Link>
                <h2 className="text-lg font-semibold">{data.fileName}</h2>
            </div>
            <dl>
                <Field label={messages.common.status}>{data.status}</Field>
                <Field label={messages.common.progress}>
                    <ProgressBar done={data.receivedBytes} total={data.size} />
                </Field>
                {data.rootHash && (
                    <Field label={messages.common.rootHash}>
                        <span className="font-mono text-xs">{data.rootHash}</span>
                    </Field>
                )}
                {data.failedReason && (
                    <Field label={messages.publishedFiles.failedReason}>
                        <span className="text-red-600">{data.failedReason}</span>
                    </Field>
                )}
                <Field label={messages.common.createdAt}>{formatTime(data.createdAt)}</Field>
                <Field label={messages.common.updatedAt}>{formatTime(data.updatedAt)}</Field>
            </dl>
            {data.rootHash && (
                <div className="flex flex-col gap-1">
                    <h3 className="font-medium">{messages.publishedFiles.shareText}</h3>
                    <CopyBox text={shareText(data)} />
                </div>
            )}
            {data.status === "Receiving" && (
                <div className="flex flex-col gap-1">
                    <p>{messages.publishedFiles.resumeHint}</p>
                    <input
                        type="file"
                        aria-label={messages.publishedFiles.resume}
                        disabled={uploader.uploading}
                        onChange={(event) => resume(event.target.files?.[0])}
                    />
                    {resumeError && (
                        <p role="alert" className="text-red-600">
                            {resumeError}
                        </p>
                    )}
                    <ErrorText error={uploader.error} />
                </div>
            )}
            <div className="flex gap-2">
                {isActivePublishedFile(data.status) && (
                    <button
                        type="button"
                        className={dangerClass}
                        disabled={cancel.isPending}
                        onClick={() => cancel.mutate()}
                    >
                        {messages.common.cancel}
                    </button>
                )}
                {isTerminalPublishedFile(data.status) && (
                    <button type="button" className={dangerClass} disabled={remove.isPending} onClick={confirmDelete}>
                        {messages.common.delete}
                    </button>
                )}
            </div>
            <ErrorText error={cancel.error ?? remove.error} />
        </section>
    );
}
