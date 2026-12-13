import { RepoLayout } from '../../../components/RepoLayout'

export default function Route({ children }: { children: React.ReactNode }) {
  return <RepoLayout>{children}</RepoLayout>
}
