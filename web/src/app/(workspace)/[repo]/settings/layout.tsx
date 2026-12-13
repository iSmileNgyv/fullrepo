import SettingsLayout from '../../../../features/settings/SettingsLayout'

export default function Route({ children }: { children: React.ReactNode }) {
  return <SettingsLayout>{children}</SettingsLayout>
}
