import type { components } from "@rantai/contracts";

type Schemas = components["schemas"];

export type InviteUserRequest = Schemas["InviteUserRequest"];
export type InvitedUserDto = Schemas["InvitedUserDto"];
export type AccessCheckRequest = Schemas["AccessCheckRequest"];
export type AccessCheckResponse = Schemas["AccessCheckResponse"];
export type IdentityProviderDto = Schemas["IdentityProviderDto"];
export type IdentityProvidersPage = Schemas["IdentityProvidersPage"];
export type CreateIdentityProviderRequest = Schemas["CreateIdentityProviderRequest"];
export type BillingPlansResponse = Schemas["BillingPlansResponse"];
export type BillingPlanDto = Schemas["BillingPlanDto"];
export type CreditsResponse = Schemas["CreditsResponse"];
export type CheckoutRequest = Schemas["CheckoutRequest"];
export type CheckoutResponse = Schemas["CheckoutResponse"];
export type Money = Schemas["Money"];
export type AdminUserList = Schemas["ListResponse_AdminUserRow"];
export type AdminUserRow = Schemas["AdminUserRow"];
export type RoleList = Schemas["ListResponse_RoleRow"];
export type RoleRow = Schemas["RoleRow"];
export type CreateRoleRequest = Schemas["CreateRoleRequest"];
export type OrgUnitList = Schemas["ListResponse_OrgUnitRow"];
export type OrgUnitRow = Schemas["OrgUnitRow"];
export type CreateOrgUnitRequest = Schemas["CreateOrgUnitRequest"];
export type AuditPage = Schemas["AuditPage"];
export type AuditEventRow = Schemas["AuditEventRow"];
export type OkResponse = Schemas["OkResponse"];
