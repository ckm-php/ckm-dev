import { EmptyState, PageHeader } from '../components';
import type { IconType } from '../components/icons';

export function PlaceholderPage({
  title,
  hint,
  icon,
}: {
  title: string;
  hint: string;
  icon?: IconType;
}) {
  return (
    <>
      <PageHeader title={title} />
      <EmptyState icon={icon} title="Coming soon" hint={hint} />
    </>
  );
}
