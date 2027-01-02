import { QueryClient } from "@tanstack/react-query";
import { createRootRoute, createRoute, createRouter, Outlet, redirect } from "@tanstack/react-router";
import { ApiError, setUnauthorizedHandler } from "./api";
import { AppLayout, NotFound } from "./app";
import { LoginScreen, SetupScreen, setupStatusQuery } from "./auth";
import { ProfileDetailScreen, ProfilesScreen } from "./profiles";
import { NewPublishedFileScreen, PublishedFileDetailScreen, PublishedFilesScreen } from "./published-files";
import { safeRedirect } from "./status";
import { SubscribedFileDetailScreen, SubscribedFilesScreen } from "./subscribed-files";

// A missing resource and a bad request are answered once; only a 5xx or a network error is retried.
export const queryClient = new QueryClient({
    defaultOptions: {
        queries: {
            retry: (count, error) => !(error instanceof ApiError && error.status < 500) && count < 5,
            retryDelay: (attempt) => Math.min(1000 * 2 ** attempt, 30_000),
        },
    },
});

const rootRoute = createRootRoute({ component: Outlet, notFoundComponent: NotFound });

const indexRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/",
    beforeLoad: () => {
        throw redirect({ to: "/published-files" });
    },
});

const setupRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/setup",
    beforeLoad: async () => {
        if (await queryClient.fetchQuery({ ...setupStatusQuery, staleTime: 0 }))
            throw redirect({ to: "/login", search: {} });
    },
    component: SetupScreen,
});

const loginRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/login",
    validateSearch: (search: Record<string, unknown>): { redirect?: string } =>
        typeof search.redirect === "string" ? { redirect: safeRedirect(search.redirect) } : {},
    beforeLoad: async () => {
        if (!(await queryClient.fetchQuery({ ...setupStatusQuery, staleTime: 0 }))) throw redirect({ to: "/setup" });
    },
    component: function Login() {
        return <LoginScreen redirect={loginRoute.useSearch().redirect} />;
    },
});

const appRoute = createRoute({ getParentRoute: () => rootRoute, id: "app", component: AppLayout });

const publishedFilesRoute = createRoute({
    getParentRoute: () => appRoute,
    path: "/published-files",
    component: PublishedFilesScreen,
});
// The literal `new` ranks above the `$publishedFileId` parameter.
const newPublishedFileRoute = createRoute({
    getParentRoute: () => appRoute,
    path: "/published-files/new",
    component: NewPublishedFileScreen,
});
const publishedFileRoute = createRoute({
    getParentRoute: () => appRoute,
    path: "/published-files/$publishedFileId",
    component: function PublishedFileDetail() {
        return <PublishedFileDetailScreen id={publishedFileRoute.useParams().publishedFileId} />;
    },
});

const subscribedFilesRoute = createRoute({
    getParentRoute: () => appRoute,
    path: "/subscribed-files",
    component: SubscribedFilesScreen,
});
const subscribedFileRoute = createRoute({
    getParentRoute: () => appRoute,
    path: "/subscribed-files/$subscribedFileId",
    component: function SubscribedFileDetail() {
        return <SubscribedFileDetailScreen id={subscribedFileRoute.useParams().subscribedFileId} />;
    },
});

const profilesRoute = createRoute({
    getParentRoute: () => appRoute,
    path: "/profiles",
    component: ProfilesScreen,
});
const profileRoute = createRoute({
    getParentRoute: () => appRoute,
    path: "/profiles/$profileId",
    component: function ProfileDetail() {
        return <ProfileDetailScreen id={profileRoute.useParams().profileId} />;
    },
});

const routeTree = rootRoute.addChildren([
    indexRoute,
    setupRoute,
    loginRoute,
    appRoute.addChildren([
        publishedFilesRoute,
        newPublishedFileRoute,
        publishedFileRoute,
        subscribedFilesRoute,
        subscribedFileRoute,
        profilesRoute,
        profileRoute,
    ]),
]);

export const router = createRouter({ routeTree });

declare module "@tanstack/react-router" {
    interface Register {
        router: typeof router;
    }
}

// An expired session sends the user to the login with the requested route kept for the return.
setUnauthorizedHandler(() => {
    const { pathname, href } = router.state.location;
    if (pathname === "/login" || pathname === "/setup") return;
    void router.navigate({ to: "/login", search: { redirect: safeRedirect(href) } });
});
