import DocsLayout from '../../../../features/docs/DocsLayout'

export default function Route({ children }: { children: React.ReactNode }) {
  return <DocsLayout>{children}</DocsLayout>
}
