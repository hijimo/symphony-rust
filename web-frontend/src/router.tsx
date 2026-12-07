import { createBrowserRouter, Navigate } from 'react-router-dom';
import AppLayout from './components/AppLayout';
import ProtectedRoute from './components/ProtectedRoute';
import Login from './pages/Login';
import AdminUsers from './pages/AdminUsers';
import AdminConcurrency from './pages/AdminConcurrency';
import AdminAlerts from './pages/AdminAlerts';
import AdminConfig from './pages/AdminConfig';
import AdminOrgConfig from './pages/AdminOrgConfig';
import Settings from './pages/Settings';
import ProjectListPage from './pages/projects/ProjectListPage';
import CreateProjectPage from './pages/projects/CreateProjectPage';
import ProjectSettingsPage from './pages/projects/ProjectSettingsPage';
import ProjectMembersPage from './pages/projects/ProjectMembersPage';
import KanbanPage from './pages/projects/KanbanPage';
import CreateIssuePage from './pages/projects/CreateIssuePage';
import IssueDetailPage from './pages/projects/IssueDetailPage';
import MrDetailPage from './pages/projects/MrDetailPage';
import OverviewKanbanPage from './pages/OverviewKanbanPage';
import { lazy, Suspense } from 'react';
import NewChangePage from './pages/projects/NewChangePage';
import InboxPage from './pages/InboxPage';
import NewRequirementPage from './pages/projects/NewRequirementPage';
import RequirementDetailPage from './pages/projects/RequirementDetailPage';

const WorkbenchPage = lazy(() => import('./pages/projects/WorkbenchPage'));

const router = createBrowserRouter([
  {
    path: '/login',
    element: <Login />,
  },
  {
    path: '/',
    element: (
      <ProtectedRoute>
        <AppLayout />
      </ProtectedRoute>
    ),
    children: [
      {
        index: true,
        element: <Navigate to="/overview" replace />,
      },
      {
        path: 'overview',
        element: <OverviewKanbanPage />,
      },
      {
        path: 'inbox',
        element: <InboxPage />,
      },
      {
        path: 'projects',
        element: <ProjectListPage />,
      },
      {
        path: 'projects/new',
        element: <CreateProjectPage />,
      },
      {
        path: 'projects/:id/settings',
        element: <ProjectSettingsPage />,
      },
      {
        path: 'projects/:id/members',
        element: <ProjectMembersPage />,
      },
      {
        path: 'projects/:id/kanban',
        element: <KanbanPage />,
      },
      {
        path: 'projects/:id/changes/new',
        element: <NewChangePage />,
      },
      {
        path: 'projects/:id/requirements/new',
        element: <NewRequirementPage />,
      },
      {
        path: 'projects/:id/requirements/:iid',
        element: <RequirementDetailPage />,
      },
      {
        path: 'projects/:id/changes/:iid',
        element: (
          <Suspense fallback={null}>
            <WorkbenchPage />
          </Suspense>
        ),
      },
      {
        path: 'projects/:id/issues/create',
        element: <CreateIssuePage />,
      },
      {
        path: 'projects/:id/issues/:iid',
        element: <IssueDetailPage />,
      },
      {
        path: 'projects/:id/mrs/:iid',
        element: <MrDetailPage />,
      },
      {
        path: 'admin/users',
        element: (
          <ProtectedRoute requireAdmin>
            <AdminUsers />
          </ProtectedRoute>
        ),
      },
      {
        path: 'admin/concurrency',
        element: (
          <ProtectedRoute requireAdmin>
            <AdminConcurrency />
          </ProtectedRoute>
        ),
      },
      {
        path: 'admin/alerts',
        element: (
          <ProtectedRoute requireAdmin>
            <AdminAlerts />
          </ProtectedRoute>
        ),
      },
      {
        path: 'admin/config',
        element: (
          <ProtectedRoute requireAdmin>
            <AdminConfig />
          </ProtectedRoute>
        ),
      },
      {
        path: 'admin/org-config',
        element: (
          <ProtectedRoute requireAdmin>
            <AdminOrgConfig />
          </ProtectedRoute>
        ),
      },
      {
        path: 'settings',
        element: <Settings />,
      },
    ],
  },
]);

export default router;
