//! Sample specs written into the `--demo` collection so the API design window
//! has something to show: a current spec with a few lint findings and the
//! previous version of it for the diff view.

use std::path::Path;

/// The current spec (some operations lack summaries on purpose).
const CURRENT: &str = r##"openapi: 3.0.3
info:
  title: Orders API
  version: 2.0.0
  description: Orders, customers and payments for the demo shop.
servers:
  - url: http://localhost:8080
    description: Local
tags:
  - name: orders
    description: Create and track orders
security:
  - bearer: []
paths:
  /orders:
    get:
      tags: [orders]
      summary: List orders
      operationId: listOrders
      parameters:
        - name: limit
          in: query
          schema: {type: integer, minimum: 1, maximum: 50, default: 20}
      responses:
        '200':
          description: A page of orders.
          content:
            application/json:
              schema:
                type: array
                items: {$ref: '#/components/schemas/Order'}
    post:
      tags: [orders]
      operationId: createOrder
      requestBody:
        required: true
        content:
          application/json:
            schema: {$ref: '#/components/schemas/NewOrder'}
      responses:
        '201':
          description: Created.
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Order'}
        '422': {description: Validation failed.}
  /orders/{orderId}:
    get:
      tags: [orders]
      summary: Get an order
      operationId: getOrder
      parameters:
        - {name: orderId, in: path, required: true, schema: {type: integer}}
      responses:
        '200':
          description: The order.
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Order'}
        '404': {description: No such order.}
    delete:
      tags: [orders]
      operationId: cancelOrder
      deprecated: true
      parameters:
        - {name: orderId, in: path, required: true, schema: {type: integer}}
      responses:
        '204': {description: Cancelled.}
components:
  securitySchemes:
    bearer: {type: http, scheme: bearer}
  schemas:
    Order:
      type: object
      required: [id, status, total]
      properties:
        id: {type: integer, format: int64}
        status: {type: string, enum: [pending, paid, shipped, cancelled]}
        total: {type: number, minimum: 0}
        currency: {type: string, minLength: 3, maxLength: 3}
    NewOrder:
      type: object
      required: [customer, total]
      properties:
        customer: {type: string, minLength: 1}
        total: {type: number, minimum: 0}
        currency: {type: string, minLength: 3, maxLength: 3}
"##;

/// The previous release: it returned `note`, allowed larger pages and had a
/// `notes` endpoint, so the diff has breaking and harmless changes.
const PREVIOUS: &str = r##"openapi: 3.0.3
info:
  title: Orders API
  version: 1.0.0
servers:
  - url: http://localhost:8080
paths:
  /orders:
    get:
      summary: List orders
      operationId: listOrders
      parameters:
        - name: limit
          in: query
          schema: {type: integer, minimum: 1, maximum: 200}
      responses:
        '200':
          description: A page of orders.
          content:
            application/json:
              schema:
                type: array
                items: {$ref: '#/components/schemas/Order'}
    post:
      summary: Create an order
      operationId: createOrder
      requestBody:
        content:
          application/json:
            schema: {$ref: '#/components/schemas/NewOrder'}
      responses:
        '201':
          description: Created.
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Order'}
  /orders/{orderId}:
    get:
      summary: Get an order
      operationId: getOrder
      parameters:
        - {name: orderId, in: path, required: true, schema: {type: integer}}
      responses:
        '200':
          description: The order.
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Order'}
        '404': {description: No such order.}
    delete:
      summary: Cancel an order
      operationId: cancelOrder
      parameters:
        - {name: orderId, in: path, required: true, schema: {type: integer}}
      responses:
        '204': {description: Cancelled.}
  /orders/{orderId}/notes:
    get:
      summary: Order notes
      operationId: listNotes
      parameters:
        - {name: orderId, in: path, required: true, schema: {type: integer}}
      responses:
        '200': {description: Notes.}
components:
  schemas:
    Order:
      type: object
      required: [id, status]
      properties:
        id: {type: integer, format: int64}
        status: {type: string, enum: [pending, paid, shipped]}
        total: {type: number}
        note: {type: string}
    NewOrder:
      type: object
      required: [customer]
      properties:
        customer: {type: string}
        total: {type: number}
"##;

/// Write `openapi.yaml` and `openapi-1.0.yaml` into `dir`.
pub fn write(dir: &Path) {
    let _ = std::fs::write(dir.join("openapi.yaml"), CURRENT);
    let _ = std::fs::write(dir.join("openapi-1.0.yaml"), PREVIOUS);
}
