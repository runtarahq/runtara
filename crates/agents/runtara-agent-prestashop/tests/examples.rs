// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fixture round-trip tests, metadata verification, request builder assertions,
//! and custom `search-customers` behavior for the PrestaShop 9 agent.

use runtara_agent_prestashop::{
    Category, Combination, CreateCategoryInput, CreateCustomerAddressInput, CreateCustomerInput,
    CreateOrderMessageInput, CreateProductInput, Customer, CustomerAddress, CustomerDetails,
    DeleteAddressInput, DeleteCategoryInput, DeleteOrderMessageInput, DeleteProductInput,
    ListAddressesInput, ListProductsInput, OrderAddress, OrderMessage, OrderReturn,
    PaginatedAddressList, PaginatedCarrierList, PaginatedCategoryList, PaginatedCombinationList,
    PaginatedCountryList, PaginatedCustomerGroupList, PaginatedLanguageList,
    PaginatedManufacturerList, PaginatedOrderMessageList, PaginatedOrderReturnStateList,
    PaginatedProductList, PaginatedSupplierList, PaginatedTaxRulesGroupList, Product,
    SearchCustomersInput, SetProductCategoriesInput, UpdateCategoryInput,
    UpdateCategoryStatusInput, UpdateCustomerAddressInput, UpdateCustomerInput,
    UpdateOrderAddressInput, UpdateOrderMessageInput, UpdateOrderReturnInput, UpdateProductInput,
    decode_search_customers,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Paths present in `original` but missing after the typed round trip.
fn lost_paths(original: &Value, round_tripped: &Value, at: &str, lost: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                let path = format!("{at}.{key}");
                match b.get(key) {
                    Some(other) => lost_paths(value, other, &path, lost),
                    None if !value.is_null() => lost.push(path),
                    None => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                lost.push(format!("{at}: {} items became {}", a.len(), b.len()));
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                lost_paths(x, y, &format!("{at}[{i}]"), lost);
            }
        }
        _ => {}
    }
}

/// Values that differ after the round trip (comparing numbers by numeric value).
fn changed_values(original: &Value, round_tripped: &Value, at: &str, changed: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                if let Some(other) = b.get(key) {
                    changed_values(value, other, &format!("{at}.{key}"), changed);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                changed_values(x, y, &format!("{at}[{i}]"), changed);
            }
        }
        (Value::Number(a), Value::Number(b)) if a.as_f64() == b.as_f64() => {}
        (a, b) if a != b => changed.push(format!("{at}: {a} became {b}")),
        _ => {}
    }
}

/// Ensures ID fields never silently become floating-point numbers.
fn float_ids(value: &Value, key: &str, at: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                float_ids(v, k, &format!("{at}.{k}"), found);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                float_ids(v, key, &format!("{at}[{i}]"), found);
            }
        }
        Value::Number(n)
            if (key == "id" || key.ends_with("Id") || key.ends_with("_id")) && n.is_f64() =>
        {
            found.push(format!("{at}: {n}"))
        }
        _ => {}
    }
}

fn check<T: DeserializeOwned + Serialize>(name: &str, original: &str) {
    let original: Value = serde_json::from_str(original).unwrap();
    let typed: T = serde_json::from_value(original.clone())
        .unwrap_or_else(|e| panic!("{name}: does not decode: {e}"));
    let round_tripped = serde_json::to_value(&typed).unwrap();
    let mut problems = Vec::new();
    lost_paths(&original, &round_tripped, name, &mut problems);
    changed_values(&original, &round_tripped, name, &mut problems);
    float_ids(&round_tripped, "", name, &mut problems);
    assert!(problems.is_empty(), "{name}:\n{}", problems.join("\n"));
}

macro_rules! answers {
    ($($test:ident: $file:literal => $type:ty),* $(,)?) => {
        $(#[test]
        fn $test() {
            check::<$type>($file, include_str!(concat!("fixtures/", $file, ".json")));
        })*
    };
}

answers! {
    list_products: "listProducts" => PaginatedProductList,
    get_product: "getProduct" => Product,
    create_product: "createProduct" => Product,
    update_product: "updateProduct" => Product,
    list_product_combinations: "listProductCombinations" => PaginatedCombinationList,
    get_product_combination: "getProductCombination" => Combination,
    list_categories: "listCategories" => PaginatedCategoryList,
    get_category: "getCategory" => Category,
    create_category: "createCategory" => Category,
    update_category: "updateCategory" => Category,
    update_category_status: "updateCategoryStatus" => Category,
    get_customer: "getCustomer" => Customer,
    get_customer_details: "getCustomerDetails" => CustomerDetails,
    create_customer: "createCustomer" => Customer,
    update_customer: "updateCustomer" => Customer,
    list_customer_groups: "listCustomerGroups" => PaginatedCustomerGroupList,
    list_addresses: "listAddresses" => PaginatedAddressList,
    get_customer_address: "getCustomerAddress" => CustomerAddress,
    create_customer_address: "createCustomerAddress" => CustomerAddress,
    update_customer_address: "updateCustomerAddress" => CustomerAddress,
    update_order_address: "updateOrderAddress" => OrderAddress,
    get_order_return: "getOrderReturn" => OrderReturn,
    update_order_return: "updateOrderReturn" => OrderReturn,
    list_order_return_states: "listOrderReturnStates" => PaginatedOrderReturnStateList,
    list_order_messages: "listOrderMessages" => PaginatedOrderMessageList,
    get_order_message: "getOrderMessage" => OrderMessage,
    create_order_message: "createOrderMessage" => OrderMessage,
    update_order_message: "updateOrderMessage" => OrderMessage,
    list_languages: "listLanguages" => PaginatedLanguageList,
    list_carriers: "listCarriers" => PaginatedCarrierList,
    list_countries: "listCountries" => PaginatedCountryList,
    list_tax_rules_groups: "listTaxRulesGroups" => PaginatedTaxRulesGroupList,
    list_manufacturers: "listManufacturers" => PaginatedManufacturerList,
    list_suppliers: "listSuppliers" => PaginatedSupplierList,
}

#[test]
fn metadata_lists_all_40_capabilities_with_expected_side_effects() {
    let info = runtara_agent_prestashop::agent_info();
    assert_eq!(info.id, "prestashop");
    assert_eq!(info.name, "PrestaShop");
    assert!(info.supports_connections);
    assert_eq!(info.integration_ids, ["prestashop_client_credentials"]);

    let mut ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    let mut expected = vec![
        "create-category",
        "create-customer",
        "create-customer-address",
        "create-order-message",
        "create-product",
        "delete-address",
        "delete-category",
        "delete-order-message",
        "delete-product",
        "get-category",
        "get-customer",
        "get-customer-address",
        "get-customer-details",
        "get-order-message",
        "get-order-return",
        "get-product",
        "get-product-combination",
        "list-addresses",
        "list-carriers",
        "list-categories",
        "list-countries",
        "list-customer-groups",
        "list-languages",
        "list-manufacturers",
        "list-order-messages",
        "list-order-return-states",
        "list-product-combinations",
        "list-products",
        "list-suppliers",
        "list-tax-rules-groups",
        "search-customers",
        "set-product-categories",
        "update-category",
        "update-category-status",
        "update-customer",
        "update-customer-address",
        "update-order-address",
        "update-order-message",
        "update-order-return",
        "update-product",
    ];
    expected.sort_unstable();
    assert_eq!(ids, expected);
    assert_eq!(ids.len(), 40);

    for capability in &info.capabilities {
        let is_write = ["create-", "update-", "delete-", "set-"]
            .iter()
            .any(|prefix| capability.id.starts_with(prefix));
        assert_eq!(
            capability.has_side_effects, is_write,
            "unexpected side_effects flag on {}",
            capability.id
        );
    }

    // Custom `search-customers` output schema includes typed `customers` items.
    let search_cap = info
        .capabilities
        .iter()
        .find(|c| c.id == "search-customers")
        .expect("search-customers registered");
    let expanded = search_cap.output.expanded();
    let customers_field = expanded
        .fields
        .as_ref()
        .and_then(|f| f.iter().find(|field| field.name == "customers"))
        .expect("customers output field");
    let item_fields = customers_field
        .items
        .as_ref()
        .and_then(|items| items.fields.as_ref())
        .expect("FoundCustomerItem fields exposed in metadata");
    assert!(
        item_fields.iter().any(|f| f.name == "idCustomer"),
        "FoundCustomerItem should expose camelCase wire name `idCustomer`"
    );
}

fn input<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn list_products_and_addresses_encode_pagination_and_deep_object_filters() {
    let req = input::<ListProductsInput>(json!({
        "limit": 10,
        "offset": 20,
        "orderBy": "productId",
        "sortOrder": "desc",
        "filters": {
            "name": "t-shirt",
            "enabled": true,
        },
    }))
    .request()
    .unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(req.path(), "/admin-api/products");
    let mut pairs = req.query_pairs().to_vec();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![
            ("filters[enabled]".into(), "true".into()),
            ("filters[name]".into(), "t-shirt".into()),
            ("limit".into(), "10".into()),
            ("offset".into(), "20".into()),
            ("orderBy".into(), "productId".into()),
            ("sortOrder".into(), "desc".into()),
        ]
    );

    let empty = input::<ListAddressesInput>(json!({ "filters": {} }))
        .request()
        .unwrap();
    assert_eq!(empty.path(), "/admin-api/addresses");
    assert!(empty.query_pairs().is_empty());
}

#[test]
fn product_and_category_write_requests_match_prestashop_wire_shapes() {
    let create_prod = input::<CreateProductInput>(json!({
        "type": "standard",
        "names": { "en-US": "Widget" },
    }))
    .request()
    .unwrap();
    assert_eq!(create_prod.method(), "POST");
    assert_eq!(create_prod.path(), "/admin-api/products");
    assert_eq!(
        create_prod.body_json(),
        Some(json!({ "type": "standard", "names": { "en-US": "Widget" } }))
    );

    // `path_parameters_win`: `productId` stays in the URL path, not the JSON body.
    let update_prod = input::<UpdateProductInput>(json!({
        "productId": 42,
        "enabled": true,
        "priceTaxExcluded": 19.99,
        "reference": "SKU-42",
    }))
    .request()
    .unwrap();
    assert_eq!(update_prod.method(), "PATCH");
    assert_eq!(update_prod.path(), "/admin-api/products/42");
    assert_eq!(
        update_prod.body_json(),
        Some(json!({
            "enabled": true,
            "priceTaxExcluded": 19.99,
            "reference": "SKU-42",
        }))
    );

    let set_cats = input::<SetProductCategoriesInput>(json!({
        "productId": 42,
        "defaultCategoryId": 2,
        "categoryIds": [2, 4],
    }))
    .request()
    .unwrap();
    assert_eq!(set_cats.method(), "POST");
    assert_eq!(set_cats.path(), "/admin-api/products/42/categories");
    assert_eq!(
        set_cats.body_json(),
        Some(json!({
            "defaultCategoryId": 2,
            "categoryIds": [2, 4],
        }))
    );

    let create_cat = input::<CreateCategoryInput>(json!({
        "parentCategoryId": 2,
        "names": { "en-US": "Seasonal" },
        "linkRewrites": { "en-US": "seasonal" },
        "isActive": true,
    }))
    .request()
    .unwrap();
    assert_eq!(create_cat.method(), "POST");
    assert_eq!(create_cat.path(), "/admin-api/categories");
    assert_eq!(
        create_cat.body_json(),
        Some(json!({
            "parentCategoryId": 2,
            "names": { "en-US": "Seasonal" },
            "linkRewrites": { "en-US": "seasonal" },
            "isActive": true,
        }))
    );
    // `isActive` is required by PrestaShop's AddCategoryCommand.
    assert!(
        serde_json::from_value::<CreateCategoryInput>(json!({
            "parentCategoryId": 2,
            "names": { "en-US": "Missing isActive" },
            "linkRewrites": { "en-US": "missing" },
        }))
        .is_err()
    );

    let update_cat = input::<UpdateCategoryInput>(json!({
        "categoryId": 10,
        "names": { "en-US": "Renamed" },
    }))
    .request()
    .unwrap();
    assert_eq!(update_cat.method(), "PATCH");
    assert_eq!(update_cat.path(), "/admin-api/categories/10");
    assert_eq!(
        update_cat.body_json(),
        Some(json!({ "names": { "en-US": "Renamed" } }))
    );

    let toggle_cat = input::<UpdateCategoryStatusInput>(json!({
        "categoryId": 10,
        "enabled": false,
    }))
    .request()
    .unwrap();
    assert_eq!(toggle_cat.method(), "PATCH");
    assert_eq!(toggle_cat.path(), "/admin-api/categories/10/status");
    assert_eq!(toggle_cat.body_json(), Some(json!({ "enabled": false })));

    let del_cat = input::<DeleteCategoryInput>(json!({
        "categoryId": 10,
        "mode": "associate_only",
    }))
    .request()
    .unwrap();
    assert_eq!(del_cat.method(), "DELETE");
    assert_eq!(del_cat.path(), "/admin-api/categories/10/associate_only");

    assert_eq!(
        input::<DeleteProductInput>(json!({ "productId": 42 }))
            .request()
            .unwrap()
            .path(),
        "/admin-api/products/42"
    );
}

#[test]
fn customer_address_return_and_order_message_requests_follow_path_parameters_win() {
    let create_cust = input::<CreateCustomerInput>(json!({
        "firstName": "Ada",
        "lastName": "Lovelace",
        "email": "ada@example.com",
        "password": "example-user-pass-value",
        "defaultGroupId": 3,
        "groupIds": [3],
    }))
    .request()
    .unwrap();
    assert_eq!(create_cust.method(), "POST");
    assert_eq!(create_cust.path(), "/admin-api/customers");

    let update_cust = input::<UpdateCustomerInput>(json!({
        "customerId": 3,
        "firstName": "Augusta",
    }))
    .request()
    .unwrap();
    assert_eq!(update_cust.method(), "PATCH");
    assert_eq!(update_cust.path(), "/admin-api/customers/3");
    assert_eq!(
        update_cust.body_json(),
        Some(json!({ "firstName": "Augusta" }))
    );

    let create_addr = input::<CreateCustomerAddressInput>(json!({
        "customerId": 3,
        "addressAlias": "Home",
        "firstName": "Augusta",
        "lastName": "Lovelace",
        "address": "10 Main St",
        "city": "London",
        "postCode": "SW1A 2AA",
        "countryId": 17,
    }))
    .request()
    .unwrap();
    assert_eq!(create_addr.method(), "POST");
    assert_eq!(create_addr.path(), "/admin-api/addresses/customers");

    let update_addr = input::<UpdateCustomerAddressInput>(json!({
        "addressId": 7,
        "city": "Manchester",
    }))
    .request()
    .unwrap();
    assert_eq!(update_addr.method(), "PATCH");
    assert_eq!(update_addr.path(), "/admin-api/addresses/customers/7");
    assert_eq!(
        update_addr.body_json(),
        Some(json!({ "city": "Manchester" }))
    );

    let update_order_addr = input::<UpdateOrderAddressInput>(json!({
        "orderId": 1,
        "addressType": "delivery_address",
        "city": "Lyon",
    }))
    .request()
    .unwrap();
    assert_eq!(update_order_addr.method(), "PATCH");
    assert_eq!(update_order_addr.path(), "/admin-api/addresses/orders/1");
    assert_eq!(
        update_order_addr.body_json(),
        Some(json!({ "addressType": "delivery_address", "city": "Lyon" }))
    );

    let update_return = input::<UpdateOrderReturnInput>(json!({
        "orderReturnId": 5,
        "orderReturnStateId": 2,
    }))
    .request()
    .unwrap();
    assert_eq!(update_return.method(), "PATCH");
    assert_eq!(update_return.path(), "/admin-api/order-returns/5");
    assert_eq!(
        update_return.body_json(),
        Some(json!({ "orderReturnStateId": 2 }))
    );

    let create_msg = input::<CreateOrderMessageInput>(json!({
        "names": { "en-US": "Shipping delay" },
        "messages": { "en-US": "Your parcel is on the way." },
    }))
    .request()
    .unwrap();
    assert_eq!(create_msg.method(), "POST");
    assert_eq!(create_msg.path(), "/admin-api/order-messages");

    let update_msg = input::<UpdateOrderMessageInput>(json!({
        "orderMessageId": 2,
        "names": { "en-US": "Updated delay" },
    }))
    .request()
    .unwrap();
    assert_eq!(update_msg.method(), "PATCH");
    assert_eq!(update_msg.path(), "/admin-api/order-messages/2");
    assert_eq!(
        update_msg.body_json(),
        Some(json!({ "names": { "en-US": "Updated delay" } }))
    );

    assert_eq!(
        input::<DeleteAddressInput>(json!({ "addressId": 7 }))
            .request()
            .unwrap()
            .path(),
        "/admin-api/addresses/7"
    );
    assert_eq!(
        input::<DeleteOrderMessageInput>(json!({ "orderMessageId": 2 }))
            .request()
            .unwrap()
            .path(),
        "/admin-api/order-messages/2"
    );
}

#[test]
fn search_customers_encodes_indexed_phrases_and_normalizes_object_or_empty_array() {
    let req = input::<SearchCustomersInput>(json!({
        "phrases": ["  john@example.com ", "", "Doe"],
    }))
    .request()
    .unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(req.path(), "/admin-api/customers/search");
    assert_eq!(
        req.query_pairs(),
        &[
            ("phrases[0]".to_string(), "john@example.com".to_string()),
            ("phrases[1]".to_string(), "Doe".to_string()),
        ]
    );

    // Rejects empty / whitespace-only phrases before calling the API.
    let err = input::<SearchCustomersInput>(json!({ "phrases": ["  ", ""] }))
        .request()
        .err()
        .expect("empty phrases should fail");
    assert_eq!(err.code, "PRESTASHOP_INVALID_REQUEST");
    assert_eq!(err.category, "permanent");

    // Normalizes ID-keyed object response and sorts ascending by idCustomer.
    let matched = decode_search_customers(json!({
        "5": {
            "idCustomer": 5,
            "firstname": "Ada",
            "lastname": "Lovelace",
            "email": "ada@example.com",
            "fullnameAndEmail": "Ada Lovelace - ada@example.com",
            "active": 1,
            "company": null,
            "idDefaultGroup": 3,
            "groups": {"3": {"id_group": "3", "name": "Customer", "default": true}}
        },
        "2": {
            "idCustomer": 2,
            "firstname": "John",
            "lastname": "Doe",
            "email": "john@example.com",
            "fullnameAndEmail": "John Doe - john@example.com",
            "active": 1,
            "idDefaultGroup": 3,
            "groups": {"3": {"id_group": "3", "name": "Customer", "default": true}}
        }
    }))
    .unwrap();
    assert_eq!(matched.customers.len(), 2);
    assert_eq!(matched.customers[0].id_customer, Some(2));
    assert_eq!(
        matched.customers[0].email.as_deref(),
        Some("john@example.com")
    );
    assert_eq!(matched.customers[1].id_customer, Some(5));
    assert_eq!(matched.customers[1].firstname.as_deref(), Some("Ada"));

    // Empty search result (`[]` from PHP) becomes an empty list.
    let empty = decode_search_customers(json!([])).unwrap();
    assert!(empty.customers.is_empty());

    // Unexpected primitive payload fails cleanly without echoing large bodies.
    let big_html = "<html>".repeat(200);
    let invalid = decode_search_customers(json!(big_html)).unwrap_err();
    assert_eq!(invalid.code, "PRESTASHOP_INVALID_RESPONSE");
    assert_eq!(invalid.category, "permanent");
    assert!(
        invalid
            .message
            .ends_with("expected object or array, got string")
    );
    assert!(!invalid.message.contains("<html>"));
}
