import { BrowserRouter, Route, Routes } from 'react-router-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { AppShell } from './components/AppShell'
import { RepoLayout } from './components/RepoLayout'
import Login from './pages/Login'
import RepoList from './pages/RepoList'
import TreePage from './pages/TreePage'
import BlobPage from './pages/BlobPage'
import BlamePage from './pages/BlamePage'
import CommitsPage from './pages/CommitsPage'
import CommitPage from './pages/CommitPage'
import ComparePage from './pages/ComparePage'
import ActivityPage from './pages/ActivityPage'
import FindingsPage from './pages/FindingsPage'
import FindingPage from './pages/FindingPage'
import SearchPage from './pages/SearchPage'
import TasksPage from './pages/TasksPage'
import TaskPage from './pages/TaskPage'
import ReleasesPage from './pages/ReleasesPage'
import ConnectAI from './pages/ConnectAI'
import PullsPage from './pages/PullsPage'
import NewPullPage from './pages/NewPullPage'
import PullPage from './pages/PullPage'
import SettingsLayout from './pages/settings/SettingsLayout'
import GeneralSettings from './pages/settings/GeneralSettings'
import MembersSettings from './pages/settings/MembersSettings'
import ProtectedPaths from './pages/settings/ProtectedPaths'
import RulesSettings from './pages/settings/RulesSettings'
import WebhooksSettings from './pages/settings/WebhooksSettings'
import TaskTokens from './pages/settings/TaskTokens'
import AutomationsSettings from './pages/settings/AutomationsSettings'
import AutomationsPage from './pages/AutomationsPage'
import ReleasesSettings from './pages/settings/ReleasesSettings'
import DocsLayout from './pages/docs/DocsLayout'
import DocsHome from './pages/docs/DocsHome'
import DocView from './pages/docs/DocView'
import ContextPage from './pages/docs/ContextPage'
import { EditDoc, NewDoc } from './pages/docs/DocEditor'
import NewReport from './pages/docs/NewReport'
import MapPage from './pages/MapPage'
import { BranchesPage, TagsPage } from './pages/RefLists'
import { ThemeProvider } from './lib/theme'
import { ApiError } from './lib/api'

const client = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 30_000,
      refetchOnWindowFocus: false,
      retry: (count, error) => !(error instanceof ApiError && error.status < 500) && count < 2,
    },
  },
})

function NotFound() {
  return <div className="p-8 text-center text-muted">Page not found.</div>
}

export default function App() {
  return (
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <BrowserRouter>
          <Routes>
            <Route path="/login" element={<Login />} />
            <Route element={<AppShell />}>
              <Route index element={<RepoList />} />
              <Route path="connect" element={<ConnectAI />} />
              <Route path=":repo" element={<RepoLayout />}>
                <Route index element={<TreePage />} />
                <Route path="tree/*" element={<TreePage />} />
                <Route path="blob/*" element={<BlobPage />} />
                <Route path="blame/*" element={<BlamePage />} />
                <Route path="commits/*" element={<CommitsPage />} />
                <Route path="commit/:id" element={<CommitPage />} />
                <Route path="branches" element={<BranchesPage />} />
                <Route path="tags" element={<TagsPage />} />
                <Route path="releases" element={<ReleasesPage />} />
                <Route path="activity" element={<ActivityPage />} />
                <Route path="findings" element={<FindingsPage />} />
                <Route path="findings/:id" element={<FindingPage />} />
                <Route path="search" element={<SearchPage />} />
                <Route path="map" element={<MapPage />} />
                <Route path="automations" element={<AutomationsPage />} />
                <Route path="tasks" element={<TasksPage />} />
                <Route path="tasks/:taskRef" element={<TaskPage />} />
                <Route path="docs" element={<DocsLayout />}>
                  <Route index element={<DocsHome />} />
                  <Route path="context" element={<ContextPage />} />
                  <Route path="new" element={<NewDoc />} />
                  <Route path="reports/new" element={<NewReport />} />
                  <Route path=":id" element={<DocView />} />
                  <Route path=":id/edit" element={<EditDoc />} />
                </Route>
                <Route path="compare/*" element={<ComparePage />} />
                <Route path="pulls" element={<PullsPage />} />
                <Route path="pulls/new" element={<NewPullPage />} />
                <Route path="pulls/:id" element={<PullPage />} />
                <Route path="settings" element={<SettingsLayout />}>
                  <Route index element={<GeneralSettings />} />
                  <Route path="members" element={<MembersSettings />} />
                  <Route path="protected-paths" element={<ProtectedPaths />} />
                  <Route path="rules" element={<RulesSettings />} />
                  <Route path="automations" element={<AutomationsSettings />} />
                  <Route path="webhooks" element={<WebhooksSettings />} />
                  <Route path="task-tokens" element={<TaskTokens />} />
                  <Route path="releases" element={<ReleasesSettings />} />
                  <Route path="*" element={<NotFound />} />
                </Route>
                <Route path="*" element={<NotFound />} />
              </Route>
            </Route>
          </Routes>
        </BrowserRouter>
      </QueryClientProvider>
    </ThemeProvider>
  )
}
