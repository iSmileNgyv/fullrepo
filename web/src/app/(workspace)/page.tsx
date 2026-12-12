import { WorkspaceFrame } from '../../components/AppShell'
import RepoList from '../../features/RepoList'

export default function Route() {
  return <WorkspaceFrame pilot="catalog"><RepoList /></WorkspaceFrame>
}
